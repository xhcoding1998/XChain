use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutingMode {
    Rule,
    Global,
    Direct,
}

impl RoutingMode {
    pub fn as_mihomo_str(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Global => "global",
            Self::Direct => "direct",
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Global,
            2 => Self::Direct,
            _ => Self::Rule,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Rule => 0,
            Self::Global => 1,
            Self::Direct => 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileMeta {
    pub id: String,
    pub name: String,
    pub url: Option<String>,
    pub file_name: String,
    pub used_bytes: u64,
    pub total_bytes: u64,
    #[serde(default)]
    pub local_down_bytes: u64,
    #[serde(default)]
    pub local_up_bytes: u64,
    pub updated_at: String,
    pub node_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomRule {
    pub id: String,
    /// "domain" (DOMAIN-SUFFIX) or "process" (PROCESS-NAME)
    pub kind: String,
    /// e.g. "openai.com" or "WeChat.exe"
    pub target: String,
    /// "proxy", "direct", or "reject"
    pub action: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

fn default_speedtest_url() -> String {
    "http://www.gstatic.com/generate_204".to_string()
}

impl CustomRule {
    pub fn to_mihomo_rule(&self, proxy_group: &str) -> String {
        let prefix = if self.kind == "process" {
            "PROCESS-NAME"
        } else {
            "DOMAIN-SUFFIX"
        };
        let target_action = match self.action.as_str() {
            "direct" => "DIRECT",
            "reject" => "REJECT",
            _ => proxy_group,
        };
        format!("{prefix},{},{target_action}", self.target.trim())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

impl Default for ThemeMode {
    fn default() -> Self {
        Self::System
    }
}

impl ThemeMode {
    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Light,
            2 => Self::Dark,
            _ => Self::System,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub dark_mode: bool,
    #[serde(default)]
    pub theme_mode: ThemeMode,
    pub gradient_preset: i32, // 0=apple, 1=aurora, 2=sunset, 3=crystal
    pub mixed_port: u16,
    pub controller_addr: String,
    pub controller_secret: String,
    pub routing_mode: RoutingMode,
    pub tun_enabled: bool,
    #[serde(default = "default_true")]
    pub sniffer_enabled: bool,
    pub system_proxy: bool,
    pub allow_lan: bool,
    pub auto_start: bool,
    pub active_profile_id: Option<String>,
    pub mihomo_binary_path: Option<String>,
    pub profiles: Vec<ProfileMeta>,
    #[serde(default)]
    pub custom_rules: Vec<CustomRule>,
    #[serde(default = "default_speedtest_url")]
    pub speedtest_url: String,
    #[serde(default = "default_true")]
    pub unified_delay: bool,
    #[serde(default = "default_true")]
    pub tcp_concurrent: bool,
    #[serde(default)]
    pub disable_ipv6: bool,
    #[serde(default)]
    pub block_quic: bool,
    #[serde(default = "default_true")]
    pub auto_connect: bool,
    #[serde(default)]
    pub selected_nodes: HashMap<String, String>,
}

impl AppSettings {
    pub fn resolve_dark(&self, system_dark: bool) -> bool {
        match self.theme_mode {
            ThemeMode::System => system_dark,
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
        }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            dark_mode: false,
            theme_mode: ThemeMode::System,
            gradient_preset: 0,
            mixed_port: 7890,
            controller_addr: "127.0.0.1:9090".to_string(),
            controller_secret: String::new(),
            routing_mode: RoutingMode::Rule,
            tun_enabled: false,
            sniffer_enabled: true,
            system_proxy: true,
            allow_lan: false,
            auto_start: false,
            active_profile_id: None,
            mihomo_binary_path: None,
            profiles: Vec::new(),
            custom_rules: Vec::new(),
            speedtest_url: default_speedtest_url(),
            unified_delay: true,
            tcp_concurrent: true,
            disable_ipv6: false,
            block_quic: false,
            auto_connect: true,
            selected_nodes: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub root: PathBuf,
    pub profiles_dir: PathBuf,
    pub settings_file: PathBuf,
    pub runtime_config_file: PathBuf,
}

impl AppPaths {
    pub fn resolve() -> Result<Self> {
        let root = if let Some(proj) = ProjectDirs::from("com", "ferrumflow", "FerrumFlow") {
            proj.data_local_dir().to_path_buf()
        } else {
            std::env::current_dir()?.join(".ferrumflow")
        };
        let profiles_dir = root.join("profiles");
        fs::create_dir_all(&profiles_dir).context("failed to create profiles directory")?;
        Ok(Self {
            settings_file: root.join("settings.json"),
            runtime_config_file: root.join("runtime.yaml"),
            profiles_dir,
            root,
        })
    }

    pub fn load_settings(&self) -> AppSettings {
        if !self.settings_file.exists() {
            return AppSettings::default();
        }
        fs::read_to_string(&self.settings_file)
            .ok()
            .and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default()
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let json = serde_json::to_string_pretty(settings)?;
        fs::write(&self.settings_file, json).context("failed to save settings.json")
    }

    pub fn profile_path(&self, file_name: &str) -> PathBuf {
        self.profiles_dir.join(file_name)
    }

    /// Locate `mihomo.exe` (explicit setting -> beside executable -> app data dir -> PATH).
    pub fn find_mihomo_binary(&self, configured: Option<&str>) -> Option<PathBuf> {
        if let Some(p) = configured {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
        let bin_name = if cfg!(windows) { "mihomo.exe" } else { "mihomo" };
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let candidate = dir.join(bin_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
                let sidecar = dir.join("core").join(bin_name);
                if sidecar.is_file() {
                    return Some(sidecar);
                }
            }
        }
        let in_data = self.root.join(bin_name);
        if in_data.is_file() {
            return Some(in_data);
        }
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(bin_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }
}

pub fn write_default_minimal_config(path: &Path, settings: &AppSettings) -> Result<()> {
    let yaml = format!(
        r#"mixed-port: {port}
allow-lan: {allow_lan}
mode: {mode}
log-level: info
external-controller: {ctrl}
tun:
  enable: {tun}
  stack: system
  auto-route: true
  auto-detect-interface: true
proxies: []
proxy-groups:
  - name: PROXY
    type: select
    proxies:
      - DIRECT
rules:
  - MATCH,PROXY
"#,
        port = settings.mixed_port,
        allow_lan = settings.allow_lan,
        mode = settings.routing_mode.as_mihomo_str(),
        ctrl = settings.controller_addr,
        tun = settings.tun_enabled,
    );
    fs::write(path, yaml).context("failed to write minimal mihomo config")
}
