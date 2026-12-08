use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const LOOPBACK_BYPASS: &str = "localhost,127.0.0.1,::1,[::1],127.0.0.0/8";
pub const BROWSER_BYPASS: &str = "<local>;localhost;127.0.0.1;[::1]";
pub const DEFAULT_WALLPAPER_PATH: &str = "";

static ID_COUNTER: AtomicU64 = AtomicU64::new(1);

pub fn generate_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed) as u128;
    let pid = std::process::id() as u128;
    let combined = nanos ^ (seq.wrapping_mul(0x9E3779B97F4A7C15)) ^ (pid << 48);
    let hi = (combined >> 64) as u64 ^ 0xA5A5_5A5A_F0F0_0F0F;
    let lo = (combined as u64).wrapping_add(seq as u64 * 0x517CC1B727220A95);
    format!("{:016x}{:016x}", hi, lo)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchKind {
    Executable = 0,
    Packaged = 1,
}

impl Default for LaunchKind {
    fn default() -> Self {
        LaunchKind::Executable
    }
}

impl Serialize for LaunchKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for LaunchKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Int(i64),
            Str(String),
        }
        match Repr::deserialize(deserializer)? {
            Repr::Int(0) => Ok(LaunchKind::Executable),
            Repr::Int(1) => Ok(LaunchKind::Packaged),
            Repr::Str(s) if s.eq_ignore_ascii_case("Executable") => Ok(LaunchKind::Executable),
            Repr::Str(s) if s.eq_ignore_ascii_case("Packaged") => Ok(LaunchKind::Packaged),
            _ => Err(serde::de::Error::custom("Invalid LaunchKind value")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectionMode {
    Environment = 0,
    Chromium = 1,
    WebView2 = 2,
}

impl Default for InjectionMode {
    fn default() -> Self {
        InjectionMode::Environment
    }
}

impl InjectionMode {
    #[allow(dead_code)]
    pub fn label(&self) -> &'static str {
        match self {
            InjectionMode::Environment => "环境变量",
            InjectionMode::Chromium => "Chromium / Electron",
            InjectionMode::WebView2 => "WebView2",
        }
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            InjectionMode::Environment => "环境变量",
            InjectionMode::Chromium => "Chromium",
            InjectionMode::WebView2 => "WebView2",
        }
    }
}

impl Serialize for InjectionMode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for InjectionMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Int(i64),
            Str(String),
        }
        match Repr::deserialize(deserializer)? {
            Repr::Int(0) => Ok(InjectionMode::Environment),
            Repr::Int(1) => Ok(InjectionMode::Chromium),
            Repr::Int(2) => Ok(InjectionMode::WebView2),
            Repr::Str(s) if s.eq_ignore_ascii_case("Environment") => Ok(InjectionMode::Environment),
            Repr::Str(s) if s.eq_ignore_ascii_case("Chromium") => Ok(InjectionMode::Chromium),
            Repr::Str(s) if s.eq_ignore_ascii_case("WebView2") => Ok(InjectionMode::WebView2),
            _ => Err(serde::de::Error::custom("Invalid InjectionMode value")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub struct ProxyProfile {
    #[serde(alias = "id", default = "generate_id")]
    pub id: String,
    #[serde(alias = "name")]
    pub name: String,
    #[serde(alias = "url")]
    pub url: String,
}

impl Default for ProxyProfile {
    fn default() -> Self {
        Self {
            id: generate_id(),
            name: "Local proxy".to_string(),
            url: "http://127.0.0.1:17890".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub struct AppEntry {
    #[serde(alias = "id", default = "generate_id")]
    pub id: String,
    #[serde(alias = "name")]
    pub name: String,
    #[serde(alias = "kind", default)]
    pub kind: LaunchKind,
    #[serde(alias = "executablePath", default)]
    pub executable_path: String,
    #[serde(alias = "packageName", default)]
    pub package_name: String,
    #[serde(alias = "packageAppId", default)]
    pub package_app_id: String,
    #[serde(alias = "arguments", default)]
    pub arguments: String,
    #[serde(alias = "workingDirectory", default)]
    pub working_directory: String,
    #[serde(alias = "injection", default)]
    pub injection: InjectionMode,
    #[serde(alias = "proxyId", default)]
    pub proxy_id: Option<String>,
    #[serde(alias = "bypass", default = "default_bypass")]
    pub bypass: String,
    #[serde(alias = "extraEnvironment", default)]
    pub extra_environment: BTreeMap<String, String>,
}

fn default_bypass() -> String {
    LOOPBACK_BYPASS.to_string()
}

impl Default for AppEntry {
    fn default() -> Self {
        Self {
            id: generate_id(),
            name: String::new(),
            kind: LaunchKind::Executable,
            executable_path: String::new(),
            package_name: String::new(),
            package_app_id: String::new(),
            arguments: String::new(),
            working_directory: String::new(),
            injection: InjectionMode::Environment,
            proxy_id: None,
            bypass: LOOPBACK_BYPASS.to_string(),
            extra_environment: BTreeMap::new(),
        }
    }
}

impl AppEntry {
    #[allow(dead_code)]
    pub fn target_summary(&self) -> String {
        if self.kind == LaunchKind::Packaged {
            format!("Microsoft Store · {}", self.package_name)
        } else {
            self.executable_path.clone()
        }
    }
}

fn default_version() -> i32 {
    1
}

fn default_theme() -> String {
    "light".to_string()
}

fn default_background_image() -> String {
    DEFAULT_WALLPAPER_PATH.to_string()
}

fn default_background_opacity() -> u8 {
    38
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LauncherConfig {
    #[serde(alias = "version", default = "default_version")]
    pub version: i32,
    #[serde(alias = "defaultProxyId", default)]
    pub default_proxy_id: Option<String>,
    #[serde(alias = "proxies", default)]
    pub proxies: Vec<ProxyProfile>,
    #[serde(alias = "apps", default)]
    pub apps: Vec<AppEntry>,
    #[serde(alias = "theme", default = "default_theme")]
    pub theme: String,
    #[serde(alias = "backgroundImage", default = "default_background_image")]
    pub background_image: String,
    #[serde(alias = "backgroundOpacity", default = "default_background_opacity")]
    pub background_opacity: u8,
    #[serde(alias = "backgroundBlur", default)]
    pub background_blur: u8,
}

impl LauncherConfig {
    pub fn create_default() -> Self {
        let proxy = ProxyProfile {
            id: generate_id(),
            name: "Local proxy".to_string(),
            url: "http://127.0.0.1:17890".to_string(),
        };
        let default_id = proxy.id.clone();
        Self {
            version: 1,
            default_proxy_id: Some(default_id),
            proxies: vec![proxy],
            apps: Vec::new(),
            theme: default_theme(),
            background_image: default_background_image(),
            background_opacity: default_background_opacity(),
            background_blur: 0,
        }
    }

    pub fn resolve_proxy<'a>(&'a self, app: &AppEntry) -> Option<&'a ProxyProfile> {
        let target_id = app.proxy_id.as_deref().or(self.default_proxy_id.as_deref())?;
        self.proxies.iter().find(|p| p.id == target_id)
    }

    pub fn default_proxy(&self) -> Option<&ProxyProfile> {
        let id = self.default_proxy_id.as_deref()?;
        self.proxies.iter().find(|p| p.id == id)
    }
}
