#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod engine;
mod icons;
mod models;
mod wv2_loader;

use config::ConfigStore;
use engine::{
    build_environment, can_reach_proxy, create_desktop_shortcut, expand_env_vars,
    find_running_by_exe, list_packaged_desktop_apps, measure_latency, resolve_shortcut_lnk,
    show_error_dialog, LaunchEngine,
};
use icons::{detect_squirrel_update, get_app_icon_png, invalidate_icon_cache};
use models::{
    generate_id, AppEntry, InjectionMode, LaunchKind, LauncherConfig, ProxyProfile,
    LOOPBACK_BYPASS,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::windows::WindowExtWindows,
    window::{Icon, WindowBuilder},
};
use wry::{
    http::{header::CONTENT_TYPE, Response, StatusCode},
    RequestAsyncResponder, WebContext, WebViewBuilder, WebViewBuilderExtWindows,
};

const EMBEDDED_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");
const UI_HTML: &str = include_str!("ui.html");

#[derive(Debug, Clone, Copy)]
enum UserEvent {
    Drag,
    Minimize,
    ToggleMaximize,
    Close,
}

struct SharedState {
    store: ConfigStore,
    config: Mutex<LauncherConfig>,
}

#[derive(Deserialize)]
struct RpcRequest {
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UiAppDto {
    id: String,
    name: String,
    kind: u8,
    executable_path: String,
    package_name: String,
    package_app_id: String,
    arguments: String,
    working_directory: String,
    injection: u8,
    proxy_id: Option<String>,
    bypass: String,
    extra_environment: BTreeMap<String, String>,
    tone: String,
    suggested_path: Option<String>,
}

fn compute_app_tone(app: &AppEntry) -> (String, Option<String>) {
    if app.kind == LaunchKind::Packaged {
        return ("ready".to_string(), None);
    }
    let expanded = expand_env_vars(&app.executable_path);
    if !Path::new(&expanded).exists() {
        let suggested = detect_squirrel_update(&app.executable_path);
        return ("broken".to_string(), suggested);
    }
    if !find_running_by_exe(&expanded).is_empty() {
        ("running".to_string(), None)
    } else {
        ("ready".to_string(), None)
    }
}

fn handle_rpc(state: &SharedState, method: &str, params: Value) -> Result<Value, String> {
    match method {
        "get_state" => {
            let cfg = state.config.lock().map_err(|_| "状态锁异常")?.clone();
            let apps_dto: Vec<UiAppDto> = cfg
                .apps
                .iter()
                .map(|a| {
                    let (tone, suggested_path) = compute_app_tone(a);
                    UiAppDto {
                        id: a.id.clone(),
                        name: a.name.clone(),
                        kind: a.kind as u8,
                        executable_path: a.executable_path.clone(),
                        package_name: a.package_name.clone(),
                        package_app_id: a.package_app_id.clone(),
                        arguments: a.arguments.clone(),
                        working_directory: a.working_directory.clone(),
                        injection: a.injection as u8,
                        proxy_id: a.proxy_id.clone(),
                        bypass: a.bypass.clone(),
                        extra_environment: a.extra_environment.clone(),
                        tone,
                        suggested_path,
                    }
                })
                .collect();

            let proxies_json: Vec<Value> = cfg
                .proxies
                .iter()
                .map(|p| json!({ "id": p.id, "name": p.name, "url": p.url }))
                .collect();

            let has_wp = !cfg.background_image.trim().is_empty()
                && Path::new(&expand_env_vars(&cfg.background_image)).exists();

            Ok(json!({
                "theme": cfg.theme,
                "backgroundImage": if has_wp { cfg.background_image } else { String::new() },
                "backgroundOpacity": cfg.background_opacity,
                "backgroundBlur": cfg.background_blur,
                "wallpaperUrl": if has_wp { format!("/wallpaper?t={}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)) } else { String::new() },
                "brandLogoUrl": "/brand.png",
                "defaultProxyId": cfg.default_proxy_id,
                "proxies": proxies_json,
                "apps": apps_dto,
            }))
        }

        "probe_link" => {
            let proxy_opt = state
                .config
                .lock()
                .map_err(|_| "状态锁异常")?
                .default_proxy()
                .cloned();
            let reachable = match proxy_opt {
                Some(p) => can_reach_proxy(&p.url, Duration::from_millis(1500)),
                None => false,
            };
            Ok(json!({ "reachable": reachable }))
        }

        "test_latency" => {
            let proxy = state
                .config
                .lock()
                .map_err(|_| "状态锁异常")?
                .default_proxy()
                .cloned()
                .ok_or_else(|| "尚未设置默认代理节点".to_string())?;
            let ms = measure_latency(&proxy.url)?;
            Ok(json!({ "ms": ms }))
        }

        "set_default_proxy" => {
            let id = params
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or("缺少代理 ID")?
                .to_string();
            let mut cfg = state.config.lock().map_err(|_| "状态锁异常")?;
            if !cfg.proxies.iter().any(|p| p.id == id) {
                return Err("指定的代理节点不存在".to_string());
            }
            cfg.default_proxy_id = Some(id);
            state.store.save(&cfg)?;
            Ok(json!({}))
        }

        "set_app_proxy" => {
            let app_id = params
                .get("appId")
                .and_then(|v| v.as_str())
                .ok_or("缺少应用 ID")?;
            let proxy_id = params
                .get("proxyId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let mut cfg = state.config.lock().map_err(|_| "状态锁异常")?;
            let app = cfg
                .apps
                .iter_mut()
                .find(|a| a.id == app_id)
                .ok_or("未找到对应应用")?;
            app.proxy_id = proxy_id;
            state.store.save(&cfg)?;
            Ok(json!({}))
        }

        "save_appearance" => {
            let mut cfg = state.config.lock().map_err(|_| "状态锁异常")?;
            if let Some(t) = params.get("theme").and_then(|v| v.as_str()) {
                cfg.theme = if t == "dark" {
                    "dark".to_string()
                } else {
                    "light".to_string()
                };
            }
            if let Some(bg) = params.get("backgroundImage").and_then(|v| v.as_str()) {
                cfg.background_image = bg.to_string();
            }
            if let Some(op) = params.get("backgroundOpacity").and_then(|v| v.as_u64()) {
                cfg.background_opacity = op.min(90) as u8;
            }
            if let Some(bl) = params.get("backgroundBlur").and_then(|v| v.as_u64()) {
                cfg.background_blur = bl.min(24) as u8;
            }
            state.store.save(&cfg)?;
            Ok(json!({}))
        }

        "pick_wallpaper" => {
            let picked = rfd::FileDialog::new()
                .set_title("选择背景壁纸图片")
                .add_filter("图片文件", &["png", "jpg", "jpeg", "webp", "bmp"])
                .pick_file();
            if let Some(path) = picked {
                let path_str = path.to_string_lossy().to_string();
                let mut cfg = state.config.lock().map_err(|_| "状态锁异常")?;
                cfg.background_image = path_str.clone();
                if cfg.background_opacity < 10 {
                    cfg.background_opacity = 38;
                }
                state.store.save(&cfg)?;
                Ok(json!({ "path": path_str }))
            } else {
                Ok(json!({ "path": null }))
            }
        }

        "pick_exe_or_lnk" => {
            let picked = rfd::FileDialog::new()
                .set_title("选择可执行文件或快捷方式")
                .add_filter("应用程序 / 快捷方式", &["exe", "lnk"])
                .pick_file();
            let Some(path) = picked else {
                return Ok(json!({}));
            };
            let path_str = path.to_string_lossy().to_string();
            if path_str.to_ascii_lowercase().ends_with(".lnk") {
                let (target, args, work_dir) = resolve_shortcut_lnk(&path_str)?;
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                Ok(json!({
                    "executablePath": target,
                    "suggestedName": stem,
                    "arguments": args,
                    "workingDirectory": work_dir,
                }))
            } else {
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                let parent = path
                    .parent()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                Ok(json!({
                    "executablePath": path_str,
                    "suggestedName": stem,
                    "arguments": "",
                    "workingDirectory": parent,
                }))
            }
        }

        "list_packages" => {
            let list = list_packaged_desktop_apps()?;
            let out: Vec<Value> = list
                .into_iter()
                .map(|p| {
                    json!({
                        "packageName": p.package_name,
                        "appId": p.app_id,
                        "label": p.label,
                    })
                })
                .collect();
            Ok(Value::Array(out))
        }

        "save_app" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct SaveAppInput {
                id: Option<String>,
                name: String,
                kind: u8,
                executable_path: String,
                package_name: String,
                package_app_id: String,
                proxy_id: Option<String>,
                injection: u8,
                arguments: String,
                working_directory: String,
                bypass: String,
                extra_environment: BTreeMap<String, String>,
            }
            let input: SaveAppInput =
                serde_json::from_value(params).map_err(|e| format!("参数解析失败: {}", e))?;
            let name = input.name.trim().to_string();
            if name.is_empty() {
                return Err("请输入应用程序名称".to_string());
            }
            let kind = if input.kind == 1 {
                LaunchKind::Packaged
            } else {
                LaunchKind::Executable
            };
            if kind == LaunchKind::Executable {
                let exp = expand_env_vars(input.executable_path.trim());
                if !exp.to_ascii_lowercase().ends_with(".exe") || !Path::new(&exp).exists() {
                    return Err("请选择一个实际存在的本地 .exe 可执行文件".to_string());
                }
            } else if input.package_name.trim().is_empty() || input.package_app_id.trim().is_empty()
            {
                return Err("请填写或选择商店应用的 PackageName 与 AppId".to_string());
            }
            if !input.working_directory.trim().is_empty() {
                let wd = expand_env_vars(input.working_directory.trim());
                if !Path::new(&wd).is_dir() {
                    return Err("指定的工作目录不存在".to_string());
                }
            }

            let injection = match input.injection {
                1 => InjectionMode::Chromium,
                2 => InjectionMode::WebView2,
                _ => InjectionMode::Environment,
            };

            let is_new = input.id.as_deref().unwrap_or("").is_empty();
            let entry_id = input
                .id
                .filter(|s| !s.is_empty())
                .unwrap_or_else(generate_id);

            let entry = AppEntry {
                id: entry_id.clone(),
                name,
                kind,
                executable_path: input.executable_path.trim().to_string(),
                package_name: input.package_name.trim().to_string(),
                package_app_id: input.package_app_id.trim().to_string(),
                arguments: input.arguments.trim().to_string(),
                working_directory: input.working_directory.trim().to_string(),
                injection,
                proxy_id: input.proxy_id.filter(|s| !s.is_empty()),
                bypass: if input.bypass.trim().is_empty() {
                    LOOPBACK_BYPASS.to_string()
                } else {
                    input.bypass.trim().to_string()
                },
                extra_environment: input.extra_environment,
            };

            build_environment(&entry, "http://127.0.0.1:17890")?;

            let mut cfg = state.config.lock().map_err(|_| "状态锁异常")?;
            if is_new {
                cfg.apps.push(entry);
            } else if let Some(existing) = cfg.apps.iter_mut().find(|a| a.id == entry_id) {
                *existing = entry;
            }
            invalidate_icon_cache(&entry_id);
            state.store.save(&cfg)?;
            Ok(json!({ "id": entry_id }))
        }

        "repair_app_path" => {
            let id = params
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or("缺少应用 ID")?;
            let new_path = params
                .get("newPath")
                .and_then(|v| v.as_str())
                .ok_or("缺少新路径")?;
            if !Path::new(&expand_env_vars(new_path)).exists() {
                return Err("目标路径不存在".to_string());
            }
            let mut cfg = state.config.lock().map_err(|_| "状态锁异常")?;
            let app = cfg
                .apps
                .iter_mut()
                .find(|a| a.id == id)
                .ok_or("未找到对应应用")?;
            app.executable_path = new_path.to_string();
            invalidate_icon_cache(id);
            state.store.save(&cfg)?;
            Ok(json!({}))
        }

        "remove_app" => {
            let id = params
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or("缺少应用 ID")?;
            let mut cfg = state.config.lock().map_err(|_| "状态锁异常")?;
            cfg.apps.retain(|a| a.id != id);
            state.store.save(&cfg)?;
            Ok(json!({}))
        }

        "save_proxies" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct SaveProxiesInput {
                proxies: Vec<ProxyProfile>,
                default_proxy_id: Option<String>,
            }
            let input: SaveProxiesInput =
                serde_json::from_value(params).map_err(|e| format!("参数解析失败: {}", e))?;
            if input.proxies.is_empty() {
                return Err("至少需要保留一个代理节点".to_string());
            }
            let mut cfg = state.config.lock().map_err(|_| "状态锁异常")?;
            let valid_ids: std::collections::HashSet<&str> =
                input.proxies.iter().map(|p| p.id.as_str()).collect();
            for app in &mut cfg.apps {
                if let Some(ref pid) = app.proxy_id {
                    if !valid_ids.contains(pid.as_str()) {
                        app.proxy_id = None;
                    }
                }
            }
            cfg.proxies = input.proxies;
            cfg.default_proxy_id = input
                .default_proxy_id
                .filter(|id| cfg.proxies.iter().any(|p| &p.id == id))
                .or_else(|| cfg.proxies.first().map(|p| p.id.clone()));
            ConfigStore::validate(&cfg)?;
            state.store.save(&cfg)?;
            Ok(json!({}))
        }

        "launch_app" | "restart_app" => {
            let id = params
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or("缺少应用 ID")?;
            let cfg_snapshot = state.config.lock().map_err(|_| "状态锁异常")?.clone();
            let app = cfg_snapshot
                .apps
                .iter()
                .find(|a| a.id == id)
                .cloned()
                .ok_or("未找到对应的应用记录")?;
            let engine = LaunchEngine::new(state.store.clone());
            let res = if method == "restart_app" {
                engine.restart_after_exit(&cfg_snapshot, &app)?
            } else {
                engine.launch(&cfg_snapshot, &app)?
            };
            Ok(json!({ "message": res.message }))
        }

        "create_shortcut" => {
            let id = params
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or("缺少应用 ID")?;
            let app = state
                .config
                .lock()
                .map_err(|_| "状态锁异常")?
                .apps
                .iter()
                .find(|a| a.id == id)
                .cloned()
                .ok_or("未找到对应的应用记录")?;
            let path = create_desktop_shortcut(&app)?;
            Ok(json!({ "message": format!("已创建桌面快捷方式：{}", path) }))
        }

        "import_config" => {
            let Some(path) = rfd::FileDialog::new()
                .set_title("导入代理启动台配置")
                .add_filter("JSON 配置文件", &["json"])
                .pick_file()
            else {
                return Ok(json!({ "imported": false }));
            };
            let raw =
                fs::read_to_string(&path).map_err(|e| format!("读取导入文件失败: {}", e))?;
            let imported = state.store.parse(&raw)?;
            let msg = format!(
                "已导入 {} 个应用与 {} 个代理节点",
                imported.apps.len(),
                imported.proxies.len()
            );
            state.store.save(&imported)?;
            let mut cfg = state.config.lock().map_err(|_| "状态锁异常")?;
            *cfg = imported;
            Ok(json!({ "imported": true, "message": msg }))
        }

        "export_config" => {
            let Some(path) = rfd::FileDialog::new()
                .set_title("导出代理启动台配置")
                .add_filter("JSON 配置文件", &["json"])
                .set_file_name("proxy-launcher-config.json")
                .save_file()
            else {
                return Ok(json!({ "exported": false }));
            };
            let cfg = state.config.lock().map_err(|_| "状态锁异常")?.clone();
            state.store.export(&cfg, &path)?;
            Ok(json!({
                "exported": true,
                "message": format!("配置已导出至 {}", path.to_string_lossy())
            }))
        }

        "open_log" => {
            let log_path = state.store.log_path();
            if !log_path.exists() {
                return Err("暂无启动日志记录（首次启动应用后自动生成）".to_string());
            }
            let _ = std::process::Command::new("notepad.exe")
                .arg(log_path)
                .spawn();
            Ok(json!({}))
        }

        _ => Err(format!("未知的 RPC 方法: {}", method)),
    }
}

fn build_response(status: StatusCode, mime: &str, body: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, mime)
        .header("Cache-Control", "no-cache")
        .body(body)
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn guess_image_mime(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".bmp") {
        "image/bmp"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else {
        "image/jpeg"
    }
}

fn extract_query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        let mut kv = pair.splitn(2, '=');
        let k = kv.next()?;
        let v = kv.next().unwrap_or("");
        if k == key {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn load_window_icon() -> Option<Icon> {
    let img = image::load_from_memory(EMBEDDED_ICON_PNG).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    Icon::from_rgba(rgba.into_raw(), w, h).ok()
}

fn apply_win11_rounded_corners(hwnd: *mut core::ffi::c_void) {
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: u32 = 2;
    unsafe {
        let pref: u32 = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 2 && args[0] == "--launch" {
        let target_id = &args[1];
        let store = ConfigStore::new(None);
        let res = store.load().and_then(|cfg| {
            let app = cfg
                .apps
                .iter()
                .find(|a| a.id.eq_ignore_ascii_case(target_id))
                .cloned()
                .ok_or_else(|| "在配置中未找到对应的应用程序 ID。".to_string())?;
            LaunchEngine::new(store).launch(&cfg, &app)
        });
        if let Err(e) = res {
            show_error_dialog("启动失败 - 代理启动台", &e);
            std::process::exit(1);
        }
        return;
    }

    let store = ConfigStore::new(None);
    let config = store.load().unwrap_or_else(|_| LauncherConfig::create_default());
    let shared = Arc::new(SharedState {
        store: store.clone(),
        config: Mutex::new(config),
    });

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let mut wb = WindowBuilder::new()
        .with_title("代理启动台")
        .with_inner_size(LogicalSize::new(1080.0, 748.0))
        .with_min_inner_size(LogicalSize::new(900.0, 600.0))
        .with_decorations(false);
    if let Some(ico) = load_window_icon() {
        wb = wb.with_window_icon(Some(ico));
    }
    let window = wb.build(&event_loop).expect("创建主窗口失败");
    apply_win11_rounded_corners(window.hwnd() as *mut _);

    let mut web_context = WebContext::new(Some(store.directory_path.join("webview_cache")));

    let ipc_proxy = proxy.clone();
    let proto_state = Arc::clone(&shared);

    let _webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_additional_browser_args("--no-proxy-server")
        .with_ipc_handler(move |req| match req.body().as_str() {
            "drag" => {
                let _ = ipc_proxy.send_event(UserEvent::Drag);
            }
            "minimize" => {
                let _ = ipc_proxy.send_event(UserEvent::Minimize);
            }
            "maximize" => {
                let _ = ipc_proxy.send_event(UserEvent::ToggleMaximize);
            }
            "close" => {
                let _ = ipc_proxy.send_event(UserEvent::Close);
            }
            _ => {}
        })
        .with_asynchronous_custom_protocol(
            "app".into(),
            move |_webview_id, request, responder: RequestAsyncResponder| {
                let uri = request.uri().clone();
                let path = uri.path().to_string();
                let query = uri.query().map(|s| s.to_string());
                let method_http = request.method().as_str().to_uppercase();

                if method_http == "GET" && (path == "/" || path == "/index.html") {
                    responder.respond(build_response(
                        StatusCode::OK,
                        "text/html; charset=utf-8",
                        UI_HTML.as_bytes().to_vec(),
                    ));
                    return;
                }

                if method_http == "GET" && path == "/brand.png" {
                    responder.respond(build_response(
                        StatusCode::OK,
                        "image/png",
                        EMBEDDED_ICON_PNG.to_vec(),
                    ));
                    return;
                }

                let st = Arc::clone(&proto_state);
                let body_bytes = request.into_body();

                std::thread::spawn(move || {
                    if method_http == "GET" && path == "/wallpaper" {
                        let bg_path = st
                            .config
                            .lock()
                            .ok()
                            .map(|c| expand_env_vars(&c.background_image))
                            .unwrap_or_default();
                        if !bg_path.is_empty() {
                            if let Ok(bytes) = fs::read(&bg_path) {
                                let mime = guess_image_mime(&bg_path);
                                responder.respond(build_response(StatusCode::OK, mime, bytes));
                                return;
                            }
                        }
                        responder.respond(build_response(StatusCode::NOT_FOUND, "text/plain", Vec::new()));
                        return;
                    }

                    if method_http == "GET" && path == "/icon" {
                        if let Some(app_id) = extract_query_param(query.as_deref(), "id") {
                            let app_opt = st
                                .config
                                .lock()
                                .ok()
                                .and_then(|c| c.apps.iter().find(|a| a.id == app_id).cloned());
                            if let Some(app) = app_opt {
                                if let Some(png) = get_app_icon_png(&app) {
                                    responder.respond(build_response(
                                        StatusCode::OK,
                                        "image/png",
                                        png,
                                    ));
                                    return;
                                }
                            }
                        }
                        responder.respond(build_response(StatusCode::NOT_FOUND, "text/plain", Vec::new()));
                        return;
                    }

                    if method_http == "POST" && path == "/rpc" {
                        let parsed: Result<RpcRequest, _> = serde_json::from_slice(&body_bytes);
                        let resp_json = match parsed {
                            Ok(rpc_req) => match handle_rpc(&st, &rpc_req.method, rpc_req.params) {
                                Ok(val) => json!({ "ok": true, "result": val }),
                                Err(err) => json!({ "ok": false, "error": err }),
                            },
                            Err(e) => json!({ "ok": false, "error": format!("无效请求: {}", e) }),
                        };
                        let bytes = serde_json::to_vec(&resp_json).unwrap_or_default();
                        responder.respond(build_response(
                            StatusCode::OK,
                            "application/json; charset=utf-8",
                            bytes,
                        ));
                        return;
                    }

                    responder.respond(build_response(StatusCode::NOT_FOUND, "text/plain", Vec::new()));
                });
            },
        )
        .with_url("http://app.localhost/index.html")
        .build(&window)
        .expect("初始化 WebView2 视图失败");

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(ue) => match ue {
                UserEvent::Drag => {
                    let _ = window.drag_window();
                }
                UserEvent::Minimize => {
                    window.set_minimized(true);
                }
                UserEvent::ToggleMaximize => {
                    window.set_maximized(!window.is_maximized());
                }
                UserEvent::Close => {
                    *control_flow = ControlFlow::Exit;
                }
            },
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}
