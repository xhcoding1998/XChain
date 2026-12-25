use anyhow::{Result, anyhow};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use super::PlatformBridge;

pub struct MacosPlatform;

fn active_network_services() -> Vec<String> {
    let Ok(out) = Command::new("networksetup")
        .arg("-listallnetworkservices")
        .output()
    else {
        return vec!["Wi-Fi".to_string()];
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut services = Vec::new();
    for line in text.lines().skip(1) {
        let s = line.trim();
        if s.is_empty() || s.starts_with('*') {
            continue;
        }
        // Target primary network interfaces (Wi-Fi / Ethernet / USB LAN / Thunderbolt Bridge)
        let low = s.to_ascii_lowercase();
        if low.contains("wi-fi")
            || low.contains("ethernet")
            || low.contains("lan")
            || low.contains("thunderbolt")
            || low.contains("usb")
        {
            services.push(s.to_string());
        }
    }
    if services.is_empty() {
        services.push("Wi-Fi".to_string());
    }
    services
}

impl PlatformBridge for MacosPlatform {
    fn set_system_proxy(&self, enable: bool, host: &str, port: u16) -> Result<()> {
        let port_str = port.to_string();
        for svc in active_network_services() {
            if enable {
                let _ = Command::new("networksetup")
                    .args(["-setwebproxy", &svc, host, &port_str])
                    .output();
                let _ = Command::new("networksetup")
                    .args(["-setsecurewebproxy", &svc, host, &port_str])
                    .output();
                let _ = Command::new("networksetup")
                    .args(["-setsocksfirewallproxy", &svc, host, &port_str])
                    .output();
                let _ = Command::new("networksetup")
                    .args(["-setwebproxystate", &svc, "on"])
                    .output();
                let _ = Command::new("networksetup")
                    .args(["-setsecurewebproxystate", &svc, "on"])
                    .output();
                let _ = Command::new("networksetup")
                    .args(["-setsocksfirewallproxystate", &svc, "on"])
                    .output();
                let _ = Command::new("networksetup")
                    .args([
                        "-setproxybypassdomains",
                        &svc,
                        "127.0.0.1",
                        "localhost",
                        "*.local",
                        "10.0.0.0/8",
                        "172.16.0.0/12",
                        "192.168.0.0/16",
                        "100.64.0.0/10",
                    ])
                    .output();
            } else {
                let _ = Command::new("networksetup")
                    .args(["-setwebproxystate", &svc, "off"])
                    .output();
                let _ = Command::new("networksetup")
                    .args(["-setsecurewebproxystate", &svc, "off"])
                    .output();
                let _ = Command::new("networksetup")
                    .args(["-setsocksfirewallproxystate", &svc, "off"])
                    .output();
            }
        }
        Ok(())
    }

    fn set_autostart(&self, enable: bool, app_name: &str) -> Result<()> {
        let home = std::env::var("HOME").map_err(|_| anyhow!("HOME 未设置"))?;
        let agents_dir = PathBuf::from(&home).join("Library/LaunchAgents");
        let plist_path = agents_dir.join(format!("com.{}.desktop.plist", app_name.to_ascii_lowercase()));

        if enable {
            fs::create_dir_all(&agents_dir)?;
            let exe = std::env::current_exe()?;
            let plist = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.{label}.desktop</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
</dict>
</plist>
"#,
                label = app_name.to_ascii_lowercase(),
                exe = exe.display()
            );
            fs::write(&plist_path, plist)?;
        } else if plist_path.exists() {
            let _ = fs::remove_file(&plist_path);
        }
        Ok(())
    }

    fn is_elevated(&self) -> bool {
        Command::new("id")
            .arg("-u")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
            .unwrap_or(false)
    }

    fn relaunch_as_admin(&self) -> Result<()> {
        let exe = std::env::current_exe()?;
        let script = format!(
            "do shell script \"\\\"{}\\\" >/dev/null 2>&1 &\" with administrator privileges",
            exe.display()
        );
        let status = Command::new("osascript").args(["-e", &script]).status()?;
        if status.success() {
            Ok(())
        } else {
            Err(anyhow!("管理员授权被取消或失败"))
        }
    }

    fn is_system_dark_mode(&self) -> bool {
        Command::new("defaults")
            .args(["read", "-g", "AppleInterfaceStyle"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("Dark"))
            .unwrap_or(false)
    }
}
