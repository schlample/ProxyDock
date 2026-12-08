use crate::engine::validate_proxy_url;
use crate::models::LauncherConfig;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct ConfigStore {
    pub directory_path: PathBuf,
}

impl ConfigStore {
    pub fn new(directory_path: Option<PathBuf>) -> Self {
        let dir = directory_path.unwrap_or_else(|| {
            let local = std::env::var("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("."));
            local.join("ProxyLauncher")
        });
        Self {
            directory_path: dir,
        }
    }

    pub fn config_path(&self) -> PathBuf {
        self.directory_path.join("config.json")
    }

    pub fn log_path(&self) -> PathBuf {
        self.directory_path.join("launch.log")
    }

    pub fn load(&self) -> Result<LauncherConfig, String> {
        let path = self.config_path();
        if !path.exists() {
            return Ok(LauncherConfig::create_default());
        }
        let raw = fs::read_to_string(&path).map_err(|e| format!("读取配置文件失败: {}", e))?;
        self.parse(&raw)
    }

    pub fn parse(&self, json: &str) -> Result<LauncherConfig, String> {
        let cleaned = json.trim_start_matches('\u{feff}');
        let config: LauncherConfig =
            serde_json::from_str(cleaned).map_err(|e| format!("解析配置文件失败: {}", e))?;
        Self::validate(&config)?;
        Ok(config)
    }

    pub fn save(&self, config: &LauncherConfig) -> Result<(), String> {
        Self::validate(config)?;
        fs::create_dir_all(&self.directory_path)
            .map_err(|e| format!("创建配置目录失败: {}", e))?;
        let temp = self.config_path().with_extension("json.tmp");
        let serialized = serde_json::to_string_pretty(config)
            .map_err(|e| format!("序列化配置失败: {}", e))?;
        fs::write(&temp, serialized).map_err(|e| format!("写入临时配置文件失败: {}", e))?;
        fs::rename(&temp, self.config_path())
            .map_err(|e| format!("替换配置文件失败: {}", e))?;
        Ok(())
    }

    pub fn export(&self, config: &LauncherConfig, path: &Path) -> Result<(), String> {
        Self::validate(config)?;
        let serialized = serde_json::to_string_pretty(config)
            .map_err(|e| format!("序列化配置失败: {}", e))?;
        fs::write(path, serialized).map_err(|e| format!("导出配置文件失败: {}", e))?;
        Ok(())
    }

    pub fn log(&self, app_name: &str, result: &str) {
        let _ = fs::create_dir_all(&self.directory_path);
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path())
        {
            let ts = format_now_timestamp();
            let clean_app = app_name.replace('\n', " ").replace('\r', " ");
            let clean_res = result.replace('\n', " ").replace('\r', " ");
            let _ = writeln!(file, "{} | {} | {}", ts, clean_app, clean_res);
        }
    }

    pub fn validate(config: &LauncherConfig) -> Result<(), String> {
        if config.version != 1 {
            return Err("不支持的配置文件版本 (仅支持 Version 1)".to_string());
        }
        let mut proxy_ids = HashSet::new();
        for p in &config.proxies {
            if p.id.trim().is_empty() || p.name.trim().is_empty() {
                return Err("代理名称或 ID 不能为空".to_string());
            }
            if !proxy_ids.insert(p.id.to_ascii_lowercase()) {
                return Err("存在重复的代理 ID".to_string());
            }
            validate_proxy_url(&p.url)?;
        }
        if let Some(def_id) = &config.default_proxy_id {
            if !config.proxies.iter().any(|p| &p.id == def_id) {
                return Err("默认代理在代理列表中不存在".to_string());
            }
        }
        let mut app_ids = HashSet::new();
        for a in &config.apps {
            if a.id.trim().is_empty() || a.name.trim().is_empty() {
                return Err("应用程序名称或 ID 不能为空".to_string());
            }
            if !app_ids.insert(a.id.to_ascii_lowercase()) {
                return Err("存在重复的应用程序 ID".to_string());
            }
            if let Some(pid) = &a.proxy_id {
                if !config.proxies.iter().any(|p| &p.id == pid) {
                    return Err(format!("应用 '{}' 引用了不存在的代理 ID", a.name));
                }
            }
        }
        Ok(())
    }
}

fn format_now_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // Asia/Shanghai (+08:00)
    let local = secs + 8 * 3600;
    let days = local.div_euclid(86400);
    let rem = local.rem_euclid(86400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} +08:00",
        year, month, day, hour, min, sec
    )
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}
