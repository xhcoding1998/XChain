use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct ScannedApp {
    pub display_name: String,
    pub exe_name: String,
    pub exe_path: Option<String>,
    pub running: bool,
    /// Optional 32x32 RGBA8 icon pixels extracted directly from the Windows `.exe` binary.
    pub icon_rgba: Option<(u32, u32, Vec<u8>)>,
}

const IGNORED_SYSTEM_EXES: &[&str] = &[
    "system",
    "registry",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "services.exe",
    "lsass.exe",
    "svchost.exe",
    "fontdrvhost.exe",
    "winlogon.exe",
    "dwm.exe",
    "sihost.exe",
    "taskhostw.exe",
    "ctfmon.exe",
    "conhost.exe",
    "runtimebroker.exe",
    "dllhost.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
    "shellexperiencehost.exe",
    "textinputhost.exe",
    "applicationframehost.exe",
    "backgroundtaskhost.exe",
    "securityhealthservice.exe",
    "securityhealthsystray.exe",
    "msmpeng.exe",
    "nissrv.exe",
    "spoolsv.exe",
    "audiodg.exe",
    "wudfhost.exe",
    "memory compression",
    "idle",
    "unins000.exe",
    "uninstall.exe",
    "msiexec.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "ferrum-desktop.exe",
    "xchain.exe",
    "mihomo.exe",
];

fn is_ignored_exe(exe_lower: &str) -> bool {
    if !exe_lower.ends_with(".exe") {
        return true;
    }
    if exe_lower.starts_with("unins") || exe_lower.contains("uninstall") || exe_lower.contains("setup") {
        return true;
    }
    IGNORED_SYSTEM_EXES.contains(&exe_lower)
}

/// Returns `(exe_file_name, full_existing_path_if_any)` from a registry DisplayIcon string.
fn extract_exe_from_icon_path(raw: &str) -> Option<(String, Option<String>)> {
    let cleaned = raw
        .trim()
        .trim_matches('"')
        .split(',')
        .next()?
        .trim()
        .trim_matches('"');
    let p = Path::new(cleaned);
    let fname = p.file_name()?.to_str()?;
    if fname.to_ascii_lowercase().ends_with(".exe") {
        let full = if p.is_file() {
            Some(cleaned.to_string())
        } else {
            None
        };
        Some((fname.to_string(), full))
    } else {
        None
    }
}

#[cfg(windows)]
fn query_process_exe_path(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        if ok != 0 && len > 0 {
            let s = String::from_utf16_lossy(&buf[..len as usize]);
            if Path::new(&s).is_file() {
                return Some(s);
            }
        }
        None
    }
}

/// Extract a crisp 32x32 RGBA8 icon directly from a Windows `.exe` via `SHGetFileInfoW` + `GetDIBits`.
#[cfg(windows)]
fn extract_exe_icon_rgba(exe_path: &str) -> Option<(u32, u32, Vec<u8>)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
    };
    use windows_sys::Win32::UI::Shell::{
        SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx};

    let wide: Vec<u16> = std::ffi::OsStr::new(exe_path)
        .encode_wide()
        .chain(Some(0))
        .collect();

    unsafe {
        let mut shfi: SHFILEINFOW = std::mem::zeroed();
        let res = SHGetFileInfoW(
            wide.as_ptr(),
            0,
            &mut shfi,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if res == 0 || shfi.hIcon.is_null() {
            return None;
        }
        let hicon = shfi.hIcon;

        let size: i32 = 32;
        let hdc = CreateCompatibleDC(std::ptr::null_mut());
        if hdc.is_null() {
            DestroyIcon(hicon);
            return None;
        }

        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = size;
        bmi.bmiHeader.biHeight = -size; // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if hbmp.is_null() || bits.is_null() {
            DeleteDC(hdc);
            DestroyIcon(hicon);
            return None;
        }

        let old = SelectObject(hdc, hbmp);
        let byte_len = (size * size * 4) as usize;
        std::ptr::write_bytes(bits as *mut u8, 0, byte_len);

        let drawn = DrawIconEx(
            hdc,
            0,
            0,
            hicon,
            size,
            size,
            0,
            std::ptr::null_mut(),
            DI_NORMAL,
        );

        let out = if drawn != 0 {
            let src = std::slice::from_raw_parts(bits as *const u8, byte_len);
            let mut rgba = vec![0u8; byte_len];
            let mut has_alpha = false;
            for i in (0..byte_len).step_by(4) {
                if src[i + 3] != 0 {
                    has_alpha = true;
                    break;
                }
            }
            for i in (0..byte_len).step_by(4) {
                let b = src[i];
                let g = src[i + 1];
                let r = src[i + 2];
                let a = if has_alpha {
                    src[i + 3]
                } else if r != 0 || g != 0 || b != 0 {
                    255
                } else {
                    0
                };
                rgba[i] = r;
                rgba[i + 1] = g;
                rgba[i + 2] = b;
                rgba[i + 3] = a;
            }
            Some((size as u32, size as u32, rgba))
        } else {
            None
        };

        SelectObject(hdc, old);
        DeleteObject(hbmp);
        DeleteDC(hdc);
        DestroyIcon(hicon);
        out
    }
}

fn friendly_zh_name(exe_lower: &str) -> Option<&'static str> {
    match exe_lower {
        "wechat.exe" | "weixin.exe" => Some("微信"),
        "wxwork.exe" => Some("企业微信"),
        "qq.exe" | "qqnt.exe" => Some("QQ"),
        "tim.exe" => Some("TIM"),
        "dingtalk.exe" => Some("钉钉"),
        "feishu.exe" | "lark.exe" => Some("飞书"),
        "telegram.exe" => Some("Telegram 电报"),
        "discord.exe" => Some("Discord"),
        "slack.exe" => Some("Slack"),
        "chrome.exe" => Some("谷歌浏览器 Chrome"),
        "msedge.exe" => Some("Edge 浏览器"),
        "firefox.exe" => Some("火狐浏览器 Firefox"),
        "brave.exe" => Some("Brave 浏览器"),
        "opera.exe" => Some("Opera 浏览器"),
        "vivaldi.exe" => Some("Vivaldi 浏览器"),
        "arc.exe" => Some("Arc 浏览器"),
        "360chrome.exe" | "360chromex.exe" => Some("360 极速浏览器"),
        "360se.exe" => Some("360 安全浏览器"),
        "qqbrowser.exe" => Some("QQ 浏览器"),
        "sogouexplorer.exe" => Some("搜狗浏览器"),
        "cloudmusic.exe" => Some("网易云音乐"),
        "qqmusic.exe" => Some("QQ 音乐"),
        "kugou.exe" => Some("酷狗音乐"),
        "kwmusic.exe" => Some("酷我音乐"),
        "spotify.exe" => Some("Spotify 音乐"),
        "bilibili.exe" => Some("哔哩哔哩 B站"),
        "douyin.exe" => Some("抖音桌面版"),
        "qqlive.exe" => Some("腾讯视频"),
        "iqiyi.exe" | "qyclient.exe" => Some("爱奇艺"),
        "youkudesktop.exe" | "youkumedia.exe" => Some("优酷视频"),
        "potplayermini64.exe" | "potplayermini.exe" => Some("PotPlayer 播放器"),
        "vlc.exe" => Some("VLC 播放器"),
        "steam.exe" => Some("Steam 游戏平台"),
        "steamwebhelper.exe" => Some("Steam 网页组件"),
        "wegame.exe" | "tgp_daemon.exe" => Some("WeGame"),
        "epicgameslauncher.exe" => Some("Epic Games"),
        "battle.net.exe" => Some("暴雪战网"),
        "eaapp.exe" | "eadesktop.exe" => Some("EA App"),
        "ubisoftconnect.exe" => Some("育碧 Ubisoft Connect"),
        "leagueclient.exe" | "leagueclientux.exe" => Some("英雄联盟客户端"),
        "genshinimpact.exe" | "yuanshen.exe" => Some("原神"),
        "starrail.exe" => Some("崩坏：星穹铁道"),
        "baidunetdisk.exe" => Some("百度网盘"),
        "adrive.exe" => Some("阿里云盘"),
        "quark.exe" | "quarkclouddrive.exe" => Some("夸克网盘"),
        "115chrome.exe" => Some("115 网盘"),
        "thunder.exe" => Some("迅雷下载"),
        "idman.exe" => Some("IDM 下载器"),
        "motrix.exe" => Some("Motrix 下载器"),
        "qbittorrent.exe" => Some("qBittorrent"),
        "wps.exe" => Some("WPS Office"),
        "winword.exe" => Some("Word 文档"),
        "excel.exe" => Some("Excel 表格"),
        "powerpnt.exe" => Some("PowerPoint 演示"),
        "onenote.exe" => Some("OneNote 笔记"),
        "outlook.exe" | "olk.exe" => Some("Outlook 邮箱"),
        "foxmail.exe" => Some("Foxmail 邮箱"),
        "notion.exe" => Some("Notion 笔记"),
        "obsidian.exe" => Some("Obsidian 笔记"),
        "typora.exe" => Some("Typora 编辑器"),
        "code.exe" => Some("VS Code"),
        "cursor.exe" => Some("Cursor 编辑器"),
        "windsurf.exe" => Some("Windsurf 编辑器"),
        "idea64.exe" => Some("IntelliJ IDEA"),
        "pycharm64.exe" => Some("PyCharm"),
        "webstorm64.exe" => Some("WebStorm"),
        "goland64.exe" => Some("GoLand"),
        "clion64.exe" => Some("CLion"),
        "rustrover64.exe" => Some("RustRover"),
        "devenv.exe" => Some("Visual Studio"),
        "postman.exe" => Some("Postman"),
        "apifox.exe" => Some("Apifox"),
        "docker desktop.exe" => Some("Docker 桌面版"),
        "windowsterminal.exe" | "wt.exe" => Some("Windows 终端"),
        "obs64.exe" => Some("OBS 录屏直播"),
        "jianyingpro.exe" => Some("剪映专业版"),
        "photoshop.exe" => Some("Photoshop"),
        "figma.exe" => Some("Figma 设计"),
        "todesk.exe" => Some("ToDesk 远程控制"),
        "sunloginclient.exe" => Some("向日葵远程控制"),
        "everything.exe" => Some("Everything 搜索"),
        "snipaste.exe" => Some("Snipaste 截图"),
        "pixpin.exe" => Some("PixPin 截图"),
        "utools.exe" => Some("uTools 工具箱"),
        "wemeetapp.exe" => Some("腾讯会议"),
        "zoom.exe" => Some("Zoom 会议"),
        _ => None,
    }
}

/// Scan running processes + installed Windows desktop apps (pure Rust, ~15ms).
pub fn scan_local_apps() -> Vec<ScannedApp> {
    #[cfg(windows)]
    {
        let mut map: HashMap<String, ScannedApp> = HashMap::new();

        // 1. Scan installed apps from Windows Uninstall registry keys (gives friendly DisplayName!)
        use winreg::RegKey;
        use winreg::enums::*;

        let roots = [
            (HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
            (HKEY_LOCAL_MACHINE, r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
            (HKEY_LOCAL_MACHINE, r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        ];

        for (hive, path) in roots {
            let Ok(key) = RegKey::predef(hive).open_subkey(path) else {
                continue;
            };
            for sub_name in key.enum_keys().flatten() {
                let Ok(sub) = key.open_subkey(&sub_name) else {
                    continue;
                };
                let display_name: String = match sub.get_value("DisplayName") {
                    Ok(s) => s,
                    Err(_) => continue,
                };
                let display_name = display_name.trim().to_string();
                if display_name.is_empty() {
                    continue;
                }
                let exe = sub
                    .get_value::<String, _>("DisplayIcon")
                    .ok()
                    .and_then(|s| extract_exe_from_icon_path(&s));

                if let Some((exe_name, exe_path)) = exe {
                    let lower = exe_name.to_ascii_lowercase();
                    if is_ignored_exe(&lower) {
                        continue;
                    }
                    let zh_or_reg = friendly_zh_name(&lower)
                        .map(|s| s.to_string())
                        .unwrap_or(display_name);
                    map.entry(lower).or_insert(ScannedApp {
                        display_name: zh_or_reg,
                        exe_name,
                        exe_path,
                        running: false,
                        icon_rgba: None,
                    });
                }
            }
        }

        // 2. Scan currently running user processes via CreateToolhelp32Snapshot
        unsafe {
            use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
            use windows_sys::Win32::System::Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            };

            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap != INVALID_HANDLE_VALUE && !snap.is_null() {
                let mut entry: PROCESSENTRY32W = std::mem::zeroed();
                entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
                if Process32FirstW(snap, &mut entry) != 0 {
                    loop {
                        let len = entry
                            .szExeFile
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(entry.szExeFile.len());
                        let exe_name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                        let lower = exe_name.to_ascii_lowercase();
                        if !is_ignored_exe(&lower) {
                            let proc_path = query_process_exe_path(entry.th32ProcessID);
                            if let Some(existing) = map.get_mut(&lower) {
                                existing.running = true;
                                if existing.exe_path.is_none() {
                                    existing.exe_path = proc_path;
                                }
                            } else {
                                let pretty = friendly_zh_name(&lower)
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| {
                                        exe_name
                                            .strip_suffix(".exe")
                                            .or_else(|| exe_name.strip_suffix(".EXE"))
                                            .unwrap_or(&exe_name)
                                            .to_string()
                                    });
                                map.insert(
                                    lower,
                                    ScannedApp {
                                        display_name: pretty,
                                        exe_name,
                                        exe_path: proc_path,
                                        running: true,
                                        icon_rgba: None,
                                    },
                                );
                            }
                        }
                        if Process32NextW(snap, &mut entry) == 0 {
                            break;
                        }
                    }
                }
                CloseHandle(snap);
            }
        }

        let mut list: Vec<ScannedApp> = map.into_values().collect();
        // Sort: running apps first, then apps with real icons/paths, then alphabetically
        list.sort_by(|a, b| {
            b.running
                .cmp(&a.running)
                .then_with(|| b.exe_path.is_some().cmp(&a.exe_path.is_some()))
                .then_with(|| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()))
        });
        // Extract real Windows 32x32 RGBA icons directly from each `.exe` (fast: ~25ms total!)
        for app in list.iter_mut() {
            if let Some(ref p) = app.exe_path {
                app.icon_rgba = extract_exe_icon_rgba(p);
            }
        }
        list
    }

    #[cfg(target_os = "macos")]
    {
        let mut map: HashMap<String, ScannedApp> = HashMap::new();
        let mut dirs = vec![std::path::PathBuf::from("/Applications")];
        if let Ok(home) = std::env::var("HOME") {
            dirs.push(std::path::PathBuf::from(home).join("Applications"));
        }
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) != Some("app") {
                    continue;
                }
                let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if stem.eq_ignore_ascii_case("XChain") {
                    continue;
                }
                // Try to locate main binary in Contents/MacOS/
                let macos_dir = p.join("Contents/MacOS");
                let bin_name = std::fs::read_dir(&macos_dir)
                    .ok()
                    .and_then(|mut it| {
                        it.find_map(|e| {
                            let ep = e.ok()?.path();
                            if ep.is_file() {
                                ep.file_name()?.to_str().map(|s| s.to_string())
                            } else {
                                None
                            }
                        })
                    })
                    .unwrap_or_else(|| stem.to_string());
                let key = bin_name.to_ascii_lowercase();
                map.entry(key).or_insert(ScannedApp {
                    display_name: stem.to_string(),
                    exe_name: bin_name,
                    exe_path: Some(p.to_string_lossy().to_string()),
                    running: false,
                    icon_rgba: None,
                });
            }
        }
        let mut list: Vec<ScannedApp> = map.into_values().collect();
        list.sort_by(|a, b| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()));
        list
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Vec::new()
    }
}
