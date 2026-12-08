use crate::config::ConfigStore;
use crate::models::{
    AppEntry, InjectionMode, LaunchKind, LauncherConfig, BROWSER_BYPASS, LOOPBACK_BYPASS,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x08000000;

const RESERVED_PROXY_KEYS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "WS_PROXY",
    "WSS_PROXY",
    "NO_PROXY",
    "NODE_USE_ENV_PROXY",
    "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
];

#[derive(Debug, Clone)]
pub struct LaunchResult {
    pub message: String,
    #[allow(dead_code)]
    pub process_id: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ResolvedTarget {
    #[serde(alias = "executablePath")]
    pub executable_path: String,
    #[serde(alias = "workingDirectory")]
    pub working_directory: String,
    #[serde(alias = "packageFamilyName")]
    pub package_family_name: Option<String>,
    #[serde(alias = "packageAppId")]
    pub package_app_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub struct PackageChoice {
    #[serde(alias = "packageName")]
    pub package_name: String,
    #[serde(alias = "appId")]
    pub app_id: String,
    #[serde(alias = "label")]
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct ParsedProxyUrl {
    pub host: String,
    pub port: u16,
    #[allow(dead_code)]
    pub full_url: String,
}

pub fn validate_proxy_url(url: &str) -> Result<ParsedProxyUrl, String> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| matches!(c, '\r' | '\n' | '"' | '%' | ' '))
    {
        return Err(format!("无效的 HTTP 代理地址: {}", url));
    }
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| format!("代理地址必须以 http:// 开头: {}", url))?;
    let host_port = rest.strip_suffix('/').unwrap_or(rest);
    if host_port.contains('/')
        || host_port.contains('?')
        || host_port.contains('#')
        || host_port.contains('@')
    {
        return Err(format!("代理地址不应包含路径、参数或认证信息: {}", url));
    }
    let (host, port_str) = if host_port.starts_with('[') {
        let end_bracket = host_port
            .find(']')
            .ok_or_else(|| format!("无效的 IPv6 代理地址: {}", url))?;
        let h = &host_port[..=end_bracket];
        let p = host_port[end_bracket + 1..]
            .strip_prefix(':')
            .ok_or_else(|| format!("代理地址缺少端口号: {}", url))?;
        (h.to_string(), p)
    } else {
        let idx = host_port
            .rfind(':')
            .ok_or_else(|| format!("代理地址缺少端口号: {}", url))?;
        (host_port[..idx].to_string(), &host_port[idx + 1..])
    };
    if host.trim().is_empty() {
        return Err(format!("代理主机名不能为空: {}", url));
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| format!("无效的代理端口号: {}", url))?;
    if port == 0 {
        return Err(format!("代理端口号必须在 1~65535 之间: {}", url));
    }
    Ok(ParsedProxyUrl {
        host,
        port,
        full_url: format!("http://{}", host_port),
    })
}

pub fn can_reach_proxy(url: &str, timeout: Duration) -> bool {
    let Ok(parsed) = validate_proxy_url(url) else {
        return false;
    };
    connect_proxy_tcp(&parsed.host, parsed.port, timeout).is_ok()
}

fn connect_proxy_tcp(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, String> {
    let addr_str = format!("{}:{}", host, port);
    let addrs: Vec<SocketAddr> = addr_str
        .to_socket_addrs()
        .map_err(|e| format!("解析代理地址失败 ({}): {}", addr_str, e))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("无法解析代理地址: {}", addr_str));
    }
    let mut last_err = String::new();
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(last_err)
}

pub fn measure_latency(proxy_url: &str) -> Result<u32, String> {
    let parsed = validate_proxy_url(proxy_url)?;
    let targets = [
        ("www.gstatic.com", 80, "http://www.gstatic.com/generate_204"),
        ("cp.cloudflare.com", 80, "http://cp.cloudflare.com/generate_204"),
    ];
    let mut last_err = String::new();
    for (host, _port, full_url) in targets {
        match probe_http_via_proxy(&parsed, host, full_url) {
            Ok(ms) => return Ok(ms),
            Err(e) => last_err = e,
        }
    }
    Err(if last_err.is_empty() {
        "延迟测试失败".to_string()
    } else {
        last_err
    })
}

fn probe_http_via_proxy(
    proxy: &ParsedProxyUrl,
    target_host: &str,
    target_url: &str,
) -> Result<u32, String> {
    let start = Instant::now();
    let mut stream = connect_proxy_tcp(&proxy.host, proxy.port, Duration::from_secs(4))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ProxyLauncher/2.0\r\nConnection: close\r\n\r\n",
        target_url, target_host
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("发送测速请求失败: {}", e))?;
    let mut buf = [0u8; 256];
    let n = stream
        .read(&mut buf)
        .map_err(|e| format!("读取测速响应失败: {}", e))?;
    let elapsed_ms = start.elapsed().as_millis().max(1) as u32;
    if n == 0 {
        return Err("代理未返回任何数据".to_string());
    }
    let header = String::from_utf8_lossy(&buf[..n]);
    let first_line = header.lines().next().unwrap_or("");
    if first_line.contains(" 204")
        || first_line.contains(" 200")
        || first_line.contains(" 301")
        || first_line.contains(" 302")
    {
        Ok(elapsed_ms)
    } else {
        Err(format!("代理返回状态异常: {}", first_line))
    }
}

pub fn build_bypass(bypass: &str) -> String {
    let combined = format!("{},{}", LOOPBACK_BYPASS, bypass);
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for part in combined.split(|c| c == ',' || c == ';') {
        let trimmed = part.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
            result.push(trimmed.to_string());
        }
    }
    result.join(",")
}

pub fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn build_environment(
    app: &AppEntry,
    proxy_url: &str,
) -> Result<BTreeMap<String, String>, String> {
    validate_proxy_url(proxy_url)?;
    let mut env = BTreeMap::new();
    env.insert("HTTP_PROXY".to_string(), proxy_url.to_string());
    env.insert("HTTPS_PROXY".to_string(), proxy_url.to_string());
    env.insert("ALL_PROXY".to_string(), proxy_url.to_string());
    env.insert("WS_PROXY".to_string(), proxy_url.to_string());
    env.insert("WSS_PROXY".to_string(), proxy_url.to_string());
    env.insert("NO_PROXY".to_string(), build_bypass(&app.bypass));
    env.insert("NODE_USE_ENV_PROXY".to_string(), "1".to_string());

    if app.injection == InjectionMode::WebView2 {
        env.insert(
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS".to_string(),
            format!(
                "--proxy-server={} --proxy-bypass-list={}",
                proxy_url, BROWSER_BYPASS
            ),
        );
    }

    for (k, v) in &app.extra_environment {
        let key = k.trim();
        if !is_valid_env_key(key)
            || RESERVED_PROXY_KEYS
                .iter()
                .any(|rk| rk.eq_ignore_ascii_case(key))
        {
            return Err(format!("无效或保留的环境变量名: {}", key));
        }
        env.insert(key.to_string(), v.clone());
    }
    Ok(env)
}

pub fn expand_env_vars(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            let mut var_name = String::new();
            let mut closed = false;
            while let Some(&nc) = chars.peek() {
                chars.next();
                if nc == '%' {
                    closed = true;
                    break;
                }
                var_name.push(nc);
            }
            if closed && !var_name.is_empty() {
                if let Ok(val) = std::env::var(&var_name) {
                    result.push_str(&val);
                } else {
                    result.push('%');
                    result.push_str(&var_name);
                    result.push('%');
                }
            } else {
                result.push('%');
                result.push_str(&var_name);
            }
        } else {
            result.push(c);
        }
    }
    result
}

pub fn normalize_path_str(p: &str) -> String {
    let expanded = expand_env_vars(p.trim());
    let path = PathBuf::from(&expanded);
    match fs::canonicalize(&path) {
        Ok(canon) => {
            let s = canon.to_string_lossy().to_string();
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
        }
        Err(_) => expanded,
    }
}

#[derive(Debug, Clone)]
pub struct RunningProcessInfo {
    pub pid: u32,
    pub exe_path: Option<String>,
}

pub fn find_running_by_exe(executable_path: &str) -> Vec<RunningProcessInfo> {
    let target_norm = normalize_path_str(executable_path).to_ascii_lowercase();
    let Some(stem) = Path::new(&target_norm)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
    else {
        return Vec::new();
    };
    let target_exe_name = format!("{}.exe", stem);

    list_system_processes()
        .into_iter()
        .filter(|(name, _pid, _path)| name.eq_ignore_ascii_case(&target_exe_name))
        .filter_map(|(_name, pid, path_opt)| match path_opt {
            Some(ref p) => {
                let p_norm = normalize_path_str(p).to_ascii_lowercase();
                if p_norm == target_norm {
                    Some(RunningProcessInfo {
                        pid,
                        exe_path: path_opt,
                    })
                } else {
                    None
                }
            }
            None => Some(RunningProcessInfo {
                pid,
                exe_path: None,
            }),
        })
        .collect()
}

pub fn find_running_target(target: &ResolvedTarget) -> Vec<RunningProcessInfo> {
    let mut matches = find_running_by_exe(&target.executable_path);
    if target.package_family_name.is_some() {
        let prefix = format!(
            "{}\\",
            target.working_directory.trim_end_matches('\\').to_ascii_lowercase()
        );
        for (name, pid, path_opt) in list_system_processes() {
            if name.eq_ignore_ascii_case("WebViewHost.exe") {
                if let Some(ref p) = path_opt {
                    if p.to_ascii_lowercase().starts_with(&prefix) {
                        matches.push(RunningProcessInfo {
                            pid,
                            exe_path: path_opt,
                        });
                    }
                }
            }
        }
    }
    matches
}

fn list_system_processes() -> Vec<(String, u32, Option<String>)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, MAX_PATH};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let mut out = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
            return out;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe_name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                let pid = entry.th32ProcessID;
                let mut full_path = None;

                if pid > 4 {
                    let hproc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                    if !hproc.is_null() {
                        let mut buf = [0u16; (MAX_PATH as usize) * 4];
                        let mut size = buf.len() as u32;
                        if QueryFullProcessImageNameW(hproc, 0, buf.as_mut_ptr(), &mut size) != 0 {
                            full_path = Some(String::from_utf16_lossy(&buf[..size as usize]));
                        }
                        CloseHandle(hproc);
                    }
                }
                out.push((exe_name, pid, full_path));

                if Process32NextW(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
    }
    out
}

pub fn resolve_target(app: &AppEntry) -> Result<ResolvedTarget, String> {
    if app.kind == LaunchKind::Executable {
        let expanded = expand_env_vars(&app.executable_path);
        let path = PathBuf::from(&expanded);
        if !path.exists()
            || !expanded.to_ascii_lowercase().ends_with(".exe")
        {
            return Err(format!(
                "可执行文件路径无效或不存在，请重新选择 EXE: {}",
                expanded
            ));
        }
        let full_path = normalize_path_str(&expanded);
        let working_dir = if app.working_directory.trim().is_empty() {
            Path::new(&full_path)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default()
        } else {
            expand_env_vars(&app.working_directory)
        };
        if !Path::new(&working_dir).is_dir() {
            return Err(format!("工作目录不存在: {}", working_dir));
        }
        return Ok(ResolvedTarget {
            executable_path: full_path,
            working_directory: working_dir,
            package_family_name: None,
            package_app_id: None,
        });
    }

    let valid_pkg = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    };
    if !valid_pkg(&app.package_name) || !valid_pkg(&app.package_app_id) {
        return Err("商店包名与 App ID 仅允许包含字母、数字、点、下划线和连字符".to_string());
    }

    let script = format!(
        "$ErrorActionPreference='Stop'; $p=Get-AppxPackage -Name '{}' | Sort-Object Version -Descending | Select-Object -First 1; if(-not $p){{throw '当前用户未安装此商店应用包'}}; [xml]$m=Get-Content -LiteralPath (Join-Path $p.InstallLocation 'AppxManifest.xml'); $a=@($m.Package.Applications.Application) | Where-Object {{ $_.Id -eq '{}' -and $_.Executable }} | Select-Object -First 1; if(-not $a){{throw '包清单中未找到对应的 App ID 或可执行文件'}}; [pscustomobject]@{{ExecutablePath=(Join-Path $p.InstallLocation ($a.Executable -replace '/', '\\'));WorkingDirectory=$p.InstallLocation;PackageFamilyName=$p.PackageFamilyName;PackageAppId=$a.Id}} | ConvertTo-Json -Compress",
        app.package_name, app.package_app_id
    );
    let output = run_powershell(&script)?;
    let target: ResolvedTarget =
        serde_json::from_str(&output).map_err(|e| format!("解析商店应用包路径失败: {}", e))?;
    if !Path::new(&target.executable_path).exists() {
        return Err(format!("商店应用可执行文件不存在: {}", target.executable_path));
    }
    Ok(target)
}

pub fn list_packaged_desktop_apps() -> Result<Vec<PackageChoice>, String> {
    let script = "$ErrorActionPreference='SilentlyContinue'; $items=@(foreach($p in Get-AppxPackage){try{[xml]$m=Get-Content -LiteralPath (Join-Path $p.InstallLocation 'AppxManifest.xml'); foreach($a in @($m.Package.Applications.Application)){if($a.Executable){[pscustomobject]@{PackageName=$p.Name;AppId=[string]$a.Id;Label=($p.Name + ' · ' + $a.Id)}}}}catch{}}); ConvertTo-Json -InputObject $items -Compress -Depth 3";
    let output = run_powershell(script)?;
    if output.trim().is_empty() {
        return Ok(Vec::new());
    }
    if output.trim_start().starts_with('{') {
        let single: PackageChoice =
            serde_json::from_str(&output).map_err(|e| format!("解析商店列表失败: {}", e))?;
        return Ok(vec![single]);
    }
    serde_json::from_str(&output).map_err(|e| format!("解析商店列表失败: {}", e))
}

pub fn resolve_shortcut_lnk(lnk_path: &str) -> Result<(String, String, String), String> {
    let escaped = lnk_path.replace('\'', "''");
    let script = format!(
        "$sh = New-Object -ComObject WScript.Shell; $s = $sh.CreateShortcut('{}'); [pscustomobject]@{{Target=$s.TargetPath;Args=$s.Arguments;WorkDir=$s.WorkingDirectory}} | ConvertTo-Json -Compress",
        escaped
    );
    let out = run_powershell(&script)?;
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct LnkInfo {
        target: String,
        args: String,
        work_dir: String,
    }
    let info: LnkInfo =
        serde_json::from_str(&out).map_err(|e| format!("读取快捷方式失败: {}", e))?;
    Ok((info.target, info.args, info.work_dir))
}

pub fn create_desktop_shortcut(app: &AppEntry) -> Result<String, String> {
    let exe_path = std::env::current_exe()
        .map_err(|e| format!("无法获取启动台路径: {}", e))?
        .to_string_lossy()
        .to_string();
    let exe_dir = Path::new(&exe_path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let desktop = std::env::var("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Desktop"))
        .unwrap_or_else(|_| PathBuf::from("."));
    let safe_name: String = app
        .name
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let shortcut_path = desktop
        .join(format!("{} - Proxy Launcher.lnk", safe_name))
        .to_string_lossy()
        .to_string();
    let icon_loc = if app.kind == LaunchKind::Executable && Path::new(&app.executable_path).exists()
    {
        app.executable_path.clone()
    } else {
        exe_path.clone()
    };

    let script = format!(
        "$sh = New-Object -ComObject WScript.Shell; $s = $sh.CreateShortcut('{}'); $s.TargetPath = '{}'; $s.Arguments = '--launch {}'; $s.WorkingDirectory = '{}'; $s.Description = '通过代理启动台启动 {}'; $s.IconLocation = '{}'; $s.Save()",
        shortcut_path.replace('\'', "''"),
        exe_path.replace('\'', "''"),
        app.id.replace('\'', "''"),
        exe_dir.replace('\'', "''"),
        app.name.replace('\'', "''"),
        icon_loc.replace('\'', "''"),
    );
    run_powershell(&script)?;
    Ok(shortcut_path)
}

pub struct LaunchEngine {
    pub store: ConfigStore,
}

impl LaunchEngine {
    pub fn new(store: ConfigStore) -> Self {
        Self { store }
    }

    pub fn launch(&self, config: &LauncherConfig, app: &AppEntry) -> Result<LaunchResult, String> {
        let res = self.launch_inner(config, app);
        match &res {
            Ok(r) => {
                let proxy_url = config
                    .resolve_proxy(app)
                    .map(|p| p.url.as_str())
                    .unwrap_or("");
                self.store.log(
                    &app.name,
                    &format!(
                        "STARTED | {} | proxy={} | mode={:?}",
                        r.message, proxy_url, app.injection
                    ),
                );
            }
            Err(e) => {
                self.store.log(&app.name, &format!("FAILED | {}", e));
            }
        }
        res
    }

    fn launch_inner(
        &self,
        config: &LauncherConfig,
        app: &AppEntry,
    ) -> Result<LaunchResult, String> {
        let proxy = config
            .resolve_proxy(app)
            .ok_or_else(|| "未选择有效代理，请先在“管理代理”中添加并设置代理。".to_string())?;
        let parsed = validate_proxy_url(&proxy.url)?;
        let target = resolve_target(app)?;
        let existing = find_running_target(&target);
        if !existing.is_empty() {
            let pids = existing
                .iter()
                .map(|p| p.pid.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "{} 已在运行中 (PID {})。请先完全退出该程序，或点击“退出后重启”。",
                app.name, pids
            ));
        }

        if let Err(e) = connect_proxy_tcp(&parsed.host, parsed.port, Duration::from_secs(2)) {
            return Err(format!("代理端口不可达 ({}): {}", proxy.url, e));
        }

        let environment = build_environment(app, &proxy.url)?;
        if target.package_family_name.is_none() {
            launch_executable(app, &target, &environment)
        } else {
            launch_packaged(app, &target, &environment)
        }
    }

    pub fn restart_after_exit(
        &self,
        config: &LauncherConfig,
        app: &AppEntry,
    ) -> Result<LaunchResult, String> {
        let target = resolve_target(app)?;
        let existing = find_running_target(&target);
        let target_exe_norm = normalize_path_str(&target.executable_path).to_ascii_lowercase();
        let pkg_prefix = format!(
            "{}\\",
            target.working_directory.trim_end_matches('\\').to_ascii_lowercase()
        );

        let mut pids_to_close = Vec::new();
        for proc_info in &existing {
            let Some(ref path) = proc_info.exe_path else {
                return Err(format!(
                    "无法验证运行中进程的身份 (PID {})，请手动退出该程序。",
                    proc_info.pid
                ));
            };
            let p_norm = normalize_path_str(path).to_ascii_lowercase();
            let matches_identity = p_norm == target_exe_norm
                || (target.package_family_name.is_some() && p_norm.starts_with(&pkg_prefix));
            if !matches_identity {
                return Err(format!(
                    "进程身份与所选应用不匹配 (PID {})，请手动退出。",
                    proc_info.pid
                ));
            }
            if !has_visible_main_window(proc_info.pid) {
                return Err(format!(
                    "进程 PID {} 没有主窗口，请先从系统托盘或应用内部退出。",
                    proc_info.pid
                ));
            }
            pids_to_close.push(proc_info.pid);
        }

        for &pid in &pids_to_close {
            if !request_close_process_windows(pid) {
                return Err(format!("无法向进程 PID {} 发送正常关闭请求。", pid));
            }
        }

        if !pids_to_close.is_empty() {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let still_running = find_running_target(&target);
                if still_running.is_empty() {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(
                        "应用程序在 10 秒内未能完全退出，请手动关闭后再试。".to_string()
                    );
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }

        self.launch(config, app)
    }
}

fn build_arguments(app: &AppEntry, proxy_url: &str) -> String {
    let mut args = app.arguments.trim().to_string();
    if app.injection == InjectionMode::Chromium {
        if !args.is_empty() {
            args.push(' ');
        }
        args.push_str(&format!(
            "\"--proxy-server={}\" \"--proxy-bypass-list={}\"",
            proxy_url, BROWSER_BYPASS
        ));
    }
    args
}

fn launch_executable(
    app: &AppEntry,
    target: &ResolvedTarget,
    environment: &BTreeMap<String, String>,
) -> Result<LaunchResult, String> {
    let proxy_url = environment
        .get("HTTP_PROXY")
        .map(|s| s.as_str())
        .unwrap_or("");
    let raw_args = build_arguments(app, proxy_url);

    let mut cmd = Command::new(&target.executable_path);
    cmd.current_dir(&target.working_directory);
    if !raw_args.is_empty() {
        cmd.raw_arg(&raw_args);
    }
    for key in RESERVED_PROXY_KEYS {
        cmd.env_remove(key);
    }
    for (k, v) in environment {
        cmd.env(k, v);
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("启动进程失败: {}", e))?;
    let pid = child.id();
    Ok(LaunchResult {
        message: format!(
            "已启动 {} (PID {}) · 已注入 {} 代理参数",
            app.name,
            pid,
            app.injection.short_label()
        ),
        process_id: Some(pid),
    })
}

fn launch_packaged(
    app: &AppEntry,
    target: &ResolvedTarget,
    environment: &BTreeMap<String, String>,
) -> Result<LaunchResult, String> {
    let proxy_url = environment
        .get("HTTP_PROXY")
        .map(|s| s.as_str())
        .unwrap_or("");
    let args = build_arguments(app, proxy_url);
    let is_set_safe =
        |v: &str| !v.chars().any(|c| matches!(c, '"' | '%' | '^' | '!' | '\r' | '\n'));
    let is_arg_safe = |v: &str| {
        !v.chars()
            .any(|c| matches!(c, '"' | '%' | '^' | '!' | '&' | '|' | '<' | '>' | '\r' | '\n'))
    };
    if !is_set_safe(&target.executable_path)
        || !is_set_safe(&target.working_directory)
        || !is_arg_safe(&app.arguments)
        || environment.values().any(|v| !is_set_safe(v))
    {
        return Err("商店应用启动参数中包含 cmd 特殊元字符，请检查路径、参数或环境变量。".to_string());
    }

    let sets = environment
        .iter()
        .map(|(k, v)| format!("set \"{}={}\"", k, v))
        .collect::<Vec<_>>()
        .join(" && ");
    let cmd_line = format!(
        "{} && start \"\" /D \"{}\" \"{}\" {}",
        sets, target.working_directory, target.executable_path, args
    );
    let pfn = target.package_family_name.as_deref().unwrap_or("");
    let app_id = target.package_app_id.as_deref().unwrap_or("");
    let script = format!(
        "$ErrorActionPreference='Stop'; Invoke-CommandInDesktopPackage -PackageFamilyName '{}' -AppId '{}' -Command 'cmd.exe' -Args ('/d /s /c \"' + '{}' + '\"') -ErrorAction Stop",
        pfn.replace('\'', "''"),
        app_id.replace('\'', "''"),
        cmd_line.replace('\'', "''")
    );
    run_powershell(&script)?;
    Ok(LaunchResult {
        message: format!("已请求启动商店应用 {} · 代理环境已注入", app.name),
        process_id: None,
    })
}

fn run_powershell(script: &str) -> Result<String, String> {
    let utf16: Vec<u8> = script
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let encoded = base64_encode(&utf16);
    let output = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &encoded,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("无法启动 PowerShell: {}", e))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "PowerShell 执行失败".to_string()
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

struct EnumWindowCtx {
    target_pid: u32,
    found_visible: bool,
    send_close: bool,
    sent_any: bool,
}

unsafe extern "system" fn enum_windows_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::BOOL {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, GW_OWNER, WM_CLOSE,
    };
    let ctx = &mut *(lparam as *mut EnumWindowCtx);
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == ctx.target_pid {
        let is_vis = IsWindowVisible(hwnd) != 0;
        let owner = GetWindow(hwnd, GW_OWNER);
        if is_vis && owner.is_null() {
            ctx.found_visible = true;
            if ctx.send_close {
                if PostMessageW(hwnd, WM_CLOSE, 0, 0) != 0 {
                    ctx.sent_any = true;
                }
            }
        }
    }
    1
}

fn has_visible_main_window(pid: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::EnumWindows;
    let mut ctx = EnumWindowCtx {
        target_pid: pid,
        found_visible: false,
        send_close: false,
        sent_any: false,
    };
    unsafe {
        EnumWindows(
            Some(enum_windows_proc),
            (&mut ctx as *mut EnumWindowCtx) as isize,
        );
    }
    ctx.found_visible
}

fn request_close_process_windows(pid: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::EnumWindows;
    let mut ctx = EnumWindowCtx {
        target_pid: pid,
        found_visible: false,
        send_close: true,
        sent_any: false,
    };
    unsafe {
        EnumWindows(
            Some(enum_windows_proc),
            (&mut ctx as *mut EnumWindowCtx) as isize,
        );
    }
    ctx.sent_any
}

pub fn show_error_dialog(title: &str, message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let mut t_wide: Vec<u16> = title.encode_utf16().collect();
    t_wide.push(0);
    let mut m_wide: Vec<u16> = message.encode_utf16().collect();
    m_wide.push(0);
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            m_wide.as_ptr(),
            t_wide.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}
