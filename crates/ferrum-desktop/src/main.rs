#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod canvas;
mod tray;

use anyhow::Result;
use chrono::Local;
use ferrum_core::apps::{ScannedApp, scan_local_apps};
use ferrum_core::config::{AppPaths, AppSettings, CustomRule, ProfileMeta, RoutingMode, ThemeMode};
use ferrum_core::inspector::{NetworkReport, inspect_network};
use ferrum_core::kernel::download_latest_mihomo;
use ferrum_core::mihomo::{
    ConnectionItem, ConnectionsSnapshot, LogEntry, MihomoClient, MihomoProcess, ProxiesSnapshot,
    ProxyGroup, ProxyNode, TrafficTick,
};
use ferrum_core::platform::current_platform;
use ferrum_core::subscription::{
    build_runtime_config, delete_subscription_profile, import_local_yaml,
    import_subscription_url, load_proxies_from_active_profile, normalize_subscription_content,
    update_subscription_profile, validate_profile_syntax,
};
use ferrum_core::{format_bytes, format_speed};
use futures_util::stream::{self, StreamExt};
use i_slint_backend_winit::WinitWindowAccessor;
use slint::{Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex as StdMutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;
use tray_icon::menu::MenuEvent;
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

slint::include_modules!();

#[cfg(windows)]
struct SingleInstanceGuard {
    mutex_handle: windows_sys::Win32::Foundation::HANDLE,
    show_event: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl SingleInstanceGuard {
    const MUTEX_NAME: &'static str = "Local\\XChainDesktopSingleInstance_B4E2A91F\0";
    const SHOW_EVENT_NAME: &'static str = "Local\\XChainDesktopShowEvent_B4E2A91F\0";

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// Acquires the single-instance lock.
    /// Returns `Some(guard)` if this is the primary instance, or `None` if another instance is
    /// already running (after signaling that existing instance to pop its window to the foreground!).
    fn acquire_or_wake_existing() -> Option<Self> {
        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::{
            CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, OpenEventW, SetEvent,
        };

        let mutex_w = Self::to_wide(Self::MUTEX_NAME);
        let event_w = Self::to_wide(Self::SHOW_EVENT_NAME);
        unsafe {
            let mutex = CreateMutexW(std::ptr::null(), 0, mutex_w.as_ptr());
            if mutex.is_null() {
                return None;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                // Signal the already-running instance to restore & focus its window!
                let ev = OpenEventW(EVENT_MODIFY_STATE, 0, event_w.as_ptr());
                if !ev.is_null() {
                    SetEvent(ev);
                    CloseHandle(ev);
                }
                CloseHandle(mutex);
                return None;
            }
            let show_event = CreateEventW(std::ptr::null(), 0, 0, event_w.as_ptr());
            Some(Self {
                mutex_handle: mutex,
                show_event,
            })
        }
    }

    fn poll_show_request(&self) -> bool {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        if self.show_event.is_null() {
            return false;
        }
        unsafe { WaitForSingleObject(self.show_event, 0) == WAIT_OBJECT_0 }
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        unsafe {
            if !self.show_event.is_null() {
                CloseHandle(self.show_event);
            }
            if !self.mutex_handle.is_null() {
                CloseHandle(self.mutex_handle);
            }
        }
    }
}

#[cfg(not(windows))]
struct SingleInstanceGuard;

#[cfg(not(windows))]
impl SingleInstanceGuard {
    fn acquire_or_wake_existing() -> Option<Self> {
        Some(Self)
    }
    fn poll_show_request(&self) -> bool {
        false
    }
}

type StreamHandles = Arc<StdMutex<Vec<(Arc<AtomicBool>, JoinHandle<()>)>>>;

fn stop_streams(handles: &StreamHandles) {
    if let Ok(mut guard) = handles.lock() {
        for (cancel, h) in guard.drain(..) {
            cancel.store(true, Ordering::Relaxed);
            h.abort();
        }
    }
}

fn restart_streams(
    handles: &StreamHandles,
    cc: &MihomoClient,
    ttx: mpsc::Sender<TrafficTick>,
    ltx: mpsc::Sender<LogEntry>,
) {
    stop_streams(handles);
    let c1 = Arc::new(AtomicBool::new(false));
    let c2 = Arc::new(AtomicBool::new(false));
    let h1 = cc.spawn_traffic_stream(ttx, c1.clone());
    let h2 = cc.spawn_logs_stream(ltx, c2.clone());
    if let Ok(mut guard) = handles.lock() {
        guard.push((c1, h1));
        guard.push((c2, h2));
    }
}

fn is_window_active(w: &MainWindow, visible_flag: &Cell<bool>) -> bool {
    visible_flag.get() && !w.window().is_minimized()
}

enum UiEvent {
    ProxiesLoaded(ProxiesSnapshot),
    SpeedtestFinished(Vec<(String, Option<u32>)>),
    ProfileImported(Result<ProfileMeta, String>),
    ProfileUpdated(Result<ProfileMeta, String>),
    CoreDownloaded(Result<(PathBuf, String), String>),
    ConnectionsUpdated(ConnectionsSnapshot),
    NetworkChecked(NetworkReport),
    AppsScanned(Vec<ScannedApp>),
    LiveDelayUpdated(String, u32),
    LiveDelayProbeDone(String, Option<u32>),
    Log(String, String),
}

struct AppState {
    paths: AppPaths,
    settings: AppSettings,
    connected: bool,
    started_at: Instant,
    has_mihomo: bool,
    real_groups: Vec<ProxyGroup>,
    expanded_groups: HashSet<String>,
    nodes_map: HashMap<String, ProxyNode>,
    demo_nodes: Vec<ProxyNode>,
    active_group_idx: usize,
    active_node_name: String,
    prev_node_name: String,
    prev_connected: bool,
    map_transition: f32,
    search_query: String,
    sort_by_ping: bool,
    rule_search: String,
    scanned_apps: Vec<ScannedApp>,
    app_scan_query: String,
    selected_app_exes: HashSet<String>,
    web_rules_model: Rc<VecModel<UiRule>>,
    apps_model: Rc<VecModel<UiScannedApp>>,
    conn_search: String,
    latest_connections: Vec<ConnectionItem>,
    log_level_filter: i32,
    down_hist: Vec<f32>,
    up_hist: Vec<f32>,
    logs: Vec<LogEntry>,
    phase: f32,
}

impl AppState {
    fn push_log(&mut self, level: &str, payload: impl Into<String>) {
        self.logs.push(LogEntry {
            time: Local::now().format("%H:%M:%S").to_string(),
            level: level.to_uppercase(),
            payload: payload.into(),
        });
        if self.logs.len() > 250 {
            let drain = self.logs.len() - 200;
            self.logs.drain(0..drain);
        }
    }

    fn current_group_name(&self) -> String {
        if !self.real_groups.is_empty() {
            let idx = self.active_group_idx.min(self.real_groups.len() - 1);
            self.real_groups[idx].name.clone()
        } else {
            "PROXY".to_string()
        }
    }

    fn resolve_active_real_node(&self) -> Option<String> {
        let primary = self
            .real_groups
            .iter()
            .find(|g| g.kind.eq_ignore_ascii_case("Selector") || g.kind.eq_ignore_ascii_case("select"))
            .or_else(|| self.real_groups.first());
        let mut candidate = primary.map(|g| g.now.clone()).filter(|s| !s.is_empty());
        for _ in 0..3 {
            if let Some(ref c) = candidate {
                if self.nodes_map.contains_key(c) {
                    return Some(c.clone());
                }
                if let Some(nested) = self.real_groups.iter().find(|g| &g.name == c) {
                    candidate = Some(nested.now.clone());
                    continue;
                }
            }
            break;
        }
        candidate
            .filter(|c| !c.eq_ignore_ascii_case("DIRECT") && !c.eq_ignore_ascii_case("REJECT"))
            .or_else(|| self.nodes_map.keys().next().cloned())
    }
}

async fn sync_global_group(cc: &MihomoClient, preferred: Option<String>) {
    if let Some(target) = preferred.filter(|t| {
        !t.is_empty() && !t.eq_ignore_ascii_case("DIRECT") && !t.eq_ignore_ascii_case("REJECT")
    }) {
        let _ = cc.select_proxy("GLOBAL", &target).await;
        return;
    }
    if let Ok(snap) = cc.get_proxies_snapshot().await {
        let primary = snap
            .groups
            .iter()
            .find(|g| g.kind.eq_ignore_ascii_case("Selector") || g.kind.eq_ignore_ascii_case("select"))
            .or_else(|| snap.groups.first());
        let fallback = primary
            .map(|g| g.now.clone())
            .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case("DIRECT"))
            .or_else(|| snap.nodes.keys().next().cloned());
        if let Some(target) = fallback {
            let _ = cc.select_proxy("GLOBAL", &target).await;
        }
    }
}

fn copy_text_to_clipboard(text: &str) {
    #[cfg(windows)]
    {
        use std::io::Write;
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Ok(mut child) = Command::new("clip")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};
        if let Ok(mut child) = Command::new("pbcopy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }
}

fn make_demo_nodes() -> Vec<ProxyNode> {
    let items = [
        ("香港 IEPL 01", "VLESS", 28),
        ("香港 BGP 02", "HY2", 32),
        ("东京原生 01", "VLESS", 42),
        ("东京 BGP 02", "HY2", 46),
        ("新加坡 AWS 01", "Trojan", 51),
        ("新加坡直连 02", "VLESS", 55),
        ("台湾 Hinet 01", "VLESS", 36),
        ("韩国首尔 01", "HY2", 64),
        ("硅谷 AI 专线", "HY2", 124),
        ("洛杉矶 CN2", "VLESS", 136),
        ("伦敦住宅 01", "Trojan", 168),
        ("法兰克福 02", "Trojan", 182),
    ];
    items
        .into_iter()
        .map(|(name, proto, ms)| ProxyNode {
            name: name.to_string(),
            proto: proto.to_string(),
            delay_ms: Some(ms),
            group: "PROXY".to_string(),
        })
        .collect()
}

fn demo_profiles() -> Vec<ProfileMeta> {
    vec![ProfileMeta {
        id: "demo_1".into(),
        name: "示例专线订阅 · IEPL Pro".into(),
        url: None,
        file_name: "demo_1.yaml".into(),
        used_bytes: 128_400_000_000,
        total_bytes: 500_000_000_000,
        local_down_bytes: 112_200_000_000,
        local_up_bytes: 16_200_000_000,
        updated_at: "示例数据 · 请导入真实订阅".into(),
        node_count: 12,
    }]
}

static TOAST_GEN: AtomicU64 = AtomicU64::new(0);

fn show_toast(ui: &MainWindow, msg: impl Into<String>) {
    let seq = TOAST_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    ui.set_toast_message(SharedString::from(msg.into()));
    ui.set_toast_visible(true);
    let weak = ui.as_weak();
    Timer::single_shot(Duration::from_millis(2600), move || {
        if TOAST_GEN.load(Ordering::SeqCst) == seq {
            if let Some(w) = weak.upgrade() {
                w.set_toast_visible(false);
            }
        }
    });
}

fn sync_local_profile_nodes(ui: &MainWindow, st: &mut AppState) {
    if let Some(snap) = load_proxies_from_active_profile(&st.paths, &st.settings) {
        st.real_groups = snap.groups;
        st.nodes_map = snap.nodes;
        if st.active_group_idx >= st.real_groups.len() {
            st.active_group_idx = 0;
        }
        if st.expanded_groups.is_empty() {
            if let Some(first) = st.real_groups.first() {
                st.expanded_groups.insert(first.name.clone());
            }
        }
    } else {
        st.real_groups.clear();
        st.nodes_map.clear();
        st.expanded_groups.clear();
        st.active_group_idx = 0;
    }
    refresh_group_pills(ui, st);
    refresh_node_list(ui, st);
}

fn format_uptime(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
}

fn refresh_group_pills(ui: &MainWindow, st: &AppState) {
    let names: Vec<SharedString> = if !st.real_groups.is_empty() {
        st.real_groups
            .iter()
            .map(|g| SharedString::from(g.name.as_str()))
            .collect()
    } else {
        vec!["全部".into(), "低延迟".into(), "自选组".into()]
    };
    ui.set_group_names(ModelRc::new(VecModel::from(names)));
    ui.set_active_group(st.active_group_idx as i32);
}

fn refresh_node_list(ui: &MainWindow, st: &mut AppState) {
    let q = st.search_query.trim().to_lowercase();

    let mut ui_groups: Vec<UiProxyGroup> = Vec::new();
    if !st.real_groups.is_empty() {
        for grp in &st.real_groups {
            let mut list: Vec<ProxyNode> = grp
                .all
                .iter()
                .filter(|n| !matches!(n.as_str(), "DIRECT" | "REJECT"))
                .map(|name| {
                    st.nodes_map.get(name).cloned().unwrap_or_else(|| ProxyNode {
                        name: name.clone(),
                        proto: "Proxy".into(),
                        delay_ms: None,
                        group: grp.name.clone(),
                    })
                })
                .filter(|n| {
                    q.is_empty()
                        || n.name.to_lowercase().contains(&q)
                        || n.proto.to_lowercase().contains(&q)
                        || grp.name.to_lowercase().contains(&q)
                })
                .collect();

            if !q.is_empty() && list.is_empty() {
                continue;
            }
            if st.sort_by_ping {
                list.sort_by_key(|n| n.delay_ms.unwrap_or(99999));
            }

            let ui_nodes: Vec<UiNode> = list
                .iter()
                .map(|n| {
                    let ms = n.delay_ms.unwrap_or(0) as i32;
                    UiNode {
                        name: n.name.clone().into(),
                        proto: n.proto.clone().into(),
                        ping_text: if ms > 0 { format!("{ms} ms") } else { "--".into() }.into(),
                        ping_ms: ms,
                        selected: n.name == grp.now,
                    }
                })
                .collect();

            let expanded = !q.is_empty() || st.expanded_groups.contains(&grp.name);
            ui_groups.push(UiProxyGroup {
                name: grp.name.clone().into(),
                kind: grp.kind.clone().into(),
                current_node: grp.now.clone().into(),
                node_count: ui_nodes.len() as i32,
                expanded,
                nodes: ModelRc::new(VecModel::from(ui_nodes)),
            });
        }
    } else if !st.demo_nodes.is_empty() {
        let mut list: Vec<ProxyNode> = st
            .demo_nodes
            .iter()
            .filter(|n| {
                q.is_empty()
                    || n.name.to_lowercase().contains(&q)
                    || n.proto.to_lowercase().contains(&q)
            })
            .cloned()
            .collect();
        if st.sort_by_ping {
            list.sort_by_key(|n| n.delay_ms.unwrap_or(99999));
        }
        let ui_nodes: Vec<UiNode> = list
            .iter()
            .map(|n| {
                let ms = n.delay_ms.unwrap_or(0) as i32;
                UiNode {
                    name: n.name.clone().into(),
                    proto: n.proto.clone().into(),
                    ping_text: if ms > 0 { format!("{ms} ms") } else { "--".into() }.into(),
                    ping_ms: ms,
                    selected: n.name == st.active_node_name,
                }
            })
            .collect();
        if !ui_nodes.is_empty() {
            ui_groups.push(UiProxyGroup {
                name: "节点选择".into(),
                kind: "Selector".into(),
                current_node: st.active_node_name.clone().into(),
                node_count: ui_nodes.len() as i32,
                expanded: true,
                nodes: ModelRc::new(VecModel::from(ui_nodes)),
            });
        }
    }

    ui.set_proxy_groups(ModelRc::new(VecModel::from(ui_groups)));

    // Sync active node card — resolve nested groups (e.g. 节点选择 -> 自动选择 -> 洛杉矶) to the real leaf node!
    let primary_name = if !st.real_groups.is_empty() {
        st.resolve_active_real_node()
            .unwrap_or_else(|| st.real_groups[0].now.clone())
    } else {
        st.active_node_name.clone()
    };

    let active_node = if !st.real_groups.is_empty() {
        st.nodes_map.get(&primary_name).cloned()
    } else {
        st.demo_nodes.iter().find(|n| n.name == primary_name).cloned()
    };

    let prev_ui_node = ui.get_active_node_name().to_string();
    let new_node_label = if let Some(ref active) = active_node {
        active.name.clone()
    } else if !primary_name.is_empty() {
        primary_name.clone()
    } else {
        "未选择节点".to_string()
    };

    // Trigger smooth country pan/zoom transition whenever region changes!
    if !prev_ui_node.is_empty() && prev_ui_node != "未选择节点" && prev_ui_node != new_node_label {
        let (old_k, _, _, _, _) = canvas::detect_region_info(&prev_ui_node);
        let (new_k, _, _, _, _) = canvas::detect_region_info(&new_node_label);
        if old_k != new_k {
            st.prev_node_name = prev_ui_node.clone();
            st.prev_connected = st.connected;
            st.map_transition = 0.0;
        }
    }

    if let Some(active) = active_node {
        let (_, region_cn, loc_label, _, _) = canvas::detect_region_info(&active.name);
        ui.set_active_region_en(region_cn.into());
        ui.set_active_location_label(loc_label.into());
        ui.set_map_image(canvas::render_dot_world_map(
            st.phase,
            &active.name,
            &st.prev_node_name,
            st.map_transition,
            st.connected,
            st.prev_connected,
            st.settings.dark_mode,
            st.settings.gradient_preset,
        ));
        ui.set_active_node_name(active.name.into());
        ui.set_active_node_proto(active.proto.into());
        ui.set_active_node_ping(
            active
                .delay_ms
                .map(|d| format!("{d} ms"))
                .unwrap_or_else(|| "--".into())
                .into(),
        );
    } else if !primary_name.is_empty() {
        let (_, region_cn, loc_label, _, _) = canvas::detect_region_info(&primary_name);
        ui.set_active_region_en(region_cn.into());
        ui.set_active_location_label(loc_label.into());
        ui.set_map_image(canvas::render_dot_world_map(
            st.phase,
            &primary_name,
            &st.prev_node_name,
            st.map_transition,
            st.connected,
            st.prev_connected,
            st.settings.dark_mode,
            st.settings.gradient_preset,
        ));
        ui.set_active_node_name(primary_name.into());
        ui.set_active_node_proto("".into());
        ui.set_active_node_ping("".into());
    } else {
        ui.set_active_region_en("中国香港".into());
        ui.set_active_location_label("未选择节点".into());
        ui.set_map_image(canvas::render_dot_world_map(
            st.phase,
            "香港",
            &st.prev_node_name,
            1.0,
            st.connected,
            st.prev_connected,
            st.settings.dark_mode,
            st.settings.gradient_preset,
        ));
        ui.set_active_node_name("未选择节点".into());
        ui.set_active_node_proto("".into());
        ui.set_active_node_ping("".into());
    }
}

fn rule_action_label(action: &str) -> &'static str {
    match action {
        "direct" => "直连",
        "reject" => "拦截",
        _ => "走代理",
    }
}

fn app_mode_from_action(action: Option<&str>) -> (i32, &'static str) {
    match action {
        Some("proxy") => (1, "走代理"),
        Some("direct") => (2, "直连"),
        Some("reject") => (3, "拦截"),
        _ => (0, "默认规则"),
    }
}

fn refresh_custom_rules(ui: &MainWindow, st: &AppState) {
    let q = st.rule_search.trim().to_lowercase();
    let web_total = st
        .settings
        .custom_rules
        .iter()
        .filter(|r| r.kind != "process")
        .count() as i32;
    let app_total = st
        .settings
        .custom_rules
        .iter()
        .filter(|r| r.kind == "process" && r.enabled)
        .count() as i32;

    let items: Vec<UiRule> = st
        .settings
        .custom_rules
        .iter()
        .filter(|r| {
            r.kind != "process" && (q.is_empty() || r.target.to_lowercase().contains(&q))
        })
        .map(|r| UiRule {
            id: r.id.clone().into(),
            kind: r.kind.clone().into(),
            kind_label: "网址".into(),
            target: r.target.clone().into(),
            action: r.action.clone().into(),
            action_label: rule_action_label(&r.action).into(),
            enabled: r.enabled,
        })
        .collect();
    st.web_rules_model.set_vec(items);
    ui.set_web_rule_count(web_total);
    ui.set_app_rule_count(app_total);
}

fn refresh_scanned_apps(ui: &MainWindow, st: &AppState) {
    let q = st.app_scan_query.trim().to_lowercase();

    // Map lowercase exe -> configured action ("proxy" / "direct" / "reject")
    let mut configured: HashMap<String, String> = HashMap::new();
    for r in &st.settings.custom_rules {
        if r.kind == "process" && r.enabled {
            configured.insert(r.target.to_lowercase(), r.action.clone());
        }
    }

    let mut seen_exes: HashSet<String> = HashSet::new();
    let mut rows: Vec<(u8, String, UiScannedApp)> = Vec::new();

    for a in &st.scanned_apps {
        let exe_low = a.exe_name.to_lowercase();
        seen_exes.insert(exe_low.clone());
        if !q.is_empty()
            && !a.display_name.to_lowercase().contains(&q)
            && !exe_low.contains(&q)
        {
            continue;
        }
        let (mode_idx, mode_label) = app_mode_from_action(configured.get(&exe_low).map(|s| s.as_str()));
        let monogram: String = a
            .display_name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "A".into());
        let (has_icon, icon) = if let Some((w, h, ref rgba)) = a.icon_rgba {
            let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
            if buf.make_mut_bytes().len() == rgba.len() {
                buf.make_mut_bytes().copy_from_slice(rgba);
                (true, slint::Image::from_rgba8(buf))
            } else {
                (false, slint::Image::default())
            }
        } else {
            (false, slint::Image::default())
        };
        let sort_tier = if mode_idx > 0 {
            0u8
        } else if a.running {
            1u8
        } else {
            2u8
        };
        rows.push((
            sort_tier,
            a.display_name.to_lowercase(),
            UiScannedApp {
                display_name: a.display_name.clone().into(),
                exe_name: a.exe_name.clone().into(),
                monogram: monogram.into(),
                running: a.running,
                has_icon,
                icon,
                selected: st.selected_app_exes.contains(&exe_low),
                mode_idx,
                mode_label: mode_label.into(),
            },
        ));
    }

    // Ensure any previously configured process rule not in current scan is still visible at top!
    for r in &st.settings.custom_rules {
        if r.kind == "process" && r.enabled {
            let exe_low = r.target.to_lowercase();
            if seen_exes.contains(&exe_low) {
                continue;
            }
            if !q.is_empty() && !exe_low.contains(&q) {
                continue;
            }
            let (mode_idx, mode_label) = app_mode_from_action(Some(r.action.as_str()));
            let display = r
                .target
                .strip_suffix(".exe")
                .or_else(|| r.target.strip_suffix(".EXE"))
                .unwrap_or(&r.target)
                .to_string();
            let monogram: String = display
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "A".into());
            rows.push((
                0u8,
                display.to_lowercase(),
                UiScannedApp {
                    display_name: display.into(),
                    exe_name: r.target.clone().into(),
                    monogram: monogram.into(),
                    running: false,
                    has_icon: false,
                    icon: slint::Image::default(),
                    selected: st.selected_app_exes.contains(&exe_low),
                    mode_idx,
                    mode_label: mode_label.into(),
                },
            ));
        }
    }

    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let items: Vec<UiScannedApp> = rows.into_iter().take(120).map(|(_, _, item)| item).collect();
    st.apps_model.set_vec(items);
    ui.set_app_rule_count(configured.len() as i32);
    ui.set_selected_app_count(st.selected_app_exes.len() as i32);
}

fn refresh_profiles(ui: &MainWindow, st: &AppState) {
    let source = if st.settings.profiles.is_empty() && !st.has_mihomo {
        demo_profiles()
    } else {
        st.settings.profiles.clone()
    };
    let active_id = st
        .settings
        .active_profile_id
        .clone()
        .or_else(|| source.first().map(|p| p.id.clone()))
        .unwrap_or_default();

    let mut active_dash_usage = String::from("0 B");
    let mut active_dash_down = String::from("0 B");
    let mut active_dash_up = String::from("0 B");
    let mut active_dash_has_quota = false;
    let mut active_dash_nodes = String::from("0 个节点");
    let mut active_dash_name = String::from("未导入配置文件");
    let mut active_dash_progress = 0.0f32;

    let items: Vec<UiProfile> = source
        .into_iter()
        .map(|p| {
            let local_total = p.local_down_bytes.saturating_add(p.local_up_bytes);
            let is_active = p.id == active_id;
            let has_quota = p.total_bytes > 0;
            let (progress, usage_text) = if has_quota {
                let pct = (p.used_bytes as f64 / p.total_bytes as f64) as f32;
                let txt = format!(
                    "已用 {} / {} · {} 节点",
                    format_bytes(p.used_bytes),
                    format_bytes(p.total_bytes),
                    p.node_count
                );
                if is_active {
                    active_dash_has_quota = true;
                    active_dash_usage = format!(
                        "已用 {} / {}",
                        format_bytes(p.used_bytes),
                        format_bytes(p.total_bytes)
                    );
                    active_dash_down = format_bytes(p.local_down_bytes);
                    active_dash_up = format_bytes(p.local_up_bytes);
                    active_dash_nodes = format!("{} 个节点", p.node_count);
                    active_dash_name = p.name.clone();
                    active_dash_progress = pct;
                }
                (pct, txt)
            } else {
                let txt = format!(
                    "累计 {}（↓{} · ↑{}）· {} 节点",
                    format_bytes(local_total),
                    format_bytes(p.local_down_bytes),
                    format_bytes(p.local_up_bytes),
                    p.node_count
                );
                if is_active {
                    active_dash_has_quota = false;
                    active_dash_usage = format_bytes(local_total);
                    active_dash_down = format_bytes(p.local_down_bytes);
                    active_dash_up = format_bytes(p.local_up_bytes);
                    active_dash_nodes = format!("{} 个节点", p.node_count);
                    active_dash_name = p.name.clone();
                    active_dash_progress = 0.0;
                }
                (0.0, txt)
            };
            let source_url = p.url.clone().unwrap_or_default();
            UiProfile {
                active: is_active,
                has_url: p.url.is_some(),
                has_traffic: has_quota,
                id: p.id.into(),
                name: p.name.into(),
                source_url: source_url.into(),
                usage_text: usage_text.into(),
                updated_at: p.updated_at.into(),
                progress,
            }
        })
        .collect();
    ui.set_active_profile_name(active_dash_name.into());
    ui.set_active_profile_usage(active_dash_usage.into());
    ui.set_active_profile_down(active_dash_down.into());
    ui.set_active_profile_up(active_dash_up.into());
    ui.set_active_profile_has_quota(active_dash_has_quota);
    ui.set_active_profile_nodes_text(active_dash_nodes.into());
    ui.set_active_profile_progress(active_dash_progress);
    ui.set_profiles(ModelRc::new(VecModel::from(items)));
}

fn refresh_connections(ui: &MainWindow, st: &AppState) {
    let q = st.conn_search.trim().to_lowercase();
    let items: Vec<UiConnection> = st
        .latest_connections
        .iter()
        .filter(|c| {
            q.is_empty()
                || c.host.to_lowercase().contains(&q)
                || c.chain.to_lowercase().contains(&q)
        })
        .map(|c| UiConnection {
            id: c.id.clone().into(),
            host: c.host.clone().into(),
            detail: format!("{} · {}", c.chain, format_bytes(c.total_bytes)).into(),
            is_direct: c.chain.eq_ignore_ascii_case("DIRECT"),
        })
        .collect();
    ui.set_connections(ModelRc::new(VecModel::from(items)));
}

fn refresh_logs(ui: &MainWindow, st: &AppState) {
    let items: Vec<UiLog> = st
        .logs
        .iter()
        .rev()
        .filter(|l| match st.log_level_filter {
            1 => l.level.eq_ignore_ascii_case("INFO"),
            2 => l.level.eq_ignore_ascii_case("WARN") || l.level.eq_ignore_ascii_case("WARNING"),
            3 => l.level.eq_ignore_ascii_case("ERROR"),
            _ => true,
        })
        .take(80)
        .map(|l| UiLog {
            time: l.time.clone().into(),
            level: l.level.clone().into(),
            payload: l.payload.clone().into(),
        })
        .collect();
    ui.set_logs(ModelRc::new(VecModel::from(items)));
}

#[allow(clippy::too_many_arguments)]
fn spawn_speedtest_task(
    rt: &Arc<tokio::runtime::Runtime>,
    client: MihomoClient,
    proc_ref: Arc<Mutex<MihomoProcess>>,
    connected_flag: Arc<AtomicBool>,
    paths: AppPaths,
    settings: AppSettings,
    names: Vec<String>,
    ui_tx: mpsc::UnboundedSender<UiEvent>,
) {
    rt.spawn(async move {
        let mut started_temp = false;
        if !connected_flag.load(Ordering::SeqCst) {
            if let Some(bin) = paths.find_mihomo_binary(settings.mihomo_binary_path.as_deref()) {
                // Build a safe temporary config with TUN off (never touches system proxy or routes!)
                let mut temp_settings = settings.clone();
                temp_settings.tun_enabled = false;
                if let Ok(cfg) = build_runtime_config(&paths, &temp_settings) {
                    let mut guard = proc_ref.lock().await;
                    if !guard.is_running() && guard.start(&bin, &paths.root, &cfg).is_ok() {
                        started_temp = true;
                    }
                    drop(guard);
                    let _ = client.wait_until_ready(3500).await;
                }
            }
        }

        let test_url = settings.speedtest_url.clone();
        let results: Vec<(String, Option<u32>)> = stream::iter(names)
            .map(|name| {
                let cc = client.clone();
                let turl = test_url.clone();
                async move {
                    let d = cc.test_delay(&name, &turl).await.ok();
                    (name, d)
                }
            })
            .buffer_unordered(12)
            .collect()
            .await;

        if started_temp && !connected_flag.load(Ordering::SeqCst) {
            proc_ref.lock().await.stop();
        }

        let _ = ui_tx.send(UiEvent::SpeedtestFinished(results));
    });
}

fn spawn_reload_and_fetch_proxies(
    rt: &Arc<tokio::runtime::Runtime>,
    client: MihomoClient,
    paths: AppPaths,
    settings: AppSettings,
    ui_tx: mpsc::UnboundedSender<UiEvent>,
) {
    rt.spawn(async move {
        match build_runtime_config(&paths, &settings) {
            Ok(cfg) => {
                if let Err(e) = client.reload_config(&cfg).await {
                    let _ = ui_tx.send(UiEvent::Log(
                        "WARN".into(),
                        format!("热重载配置失败（可尝试重连开关）: {e}"),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                if let Ok(snap) = client.get_proxies_snapshot().await {
                    let _ = ui_tx.send(UiEvent::ProxiesLoaded(snap));
                }
            }
            Err(e) => {
                let _ = ui_tx.send(UiEvent::Log("ERROR".into(), format!("生成运行配置失败: {e}")));
            }
        }
    });
}

fn find_free_port(preferred: u16, fallback_start: u16) -> u16 {
    if std::net::TcpListener::bind(("127.0.0.1", preferred)).is_ok() {
        return preferred;
    }
    for p in fallback_start..fallback_start.saturating_add(100) {
        if std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
    }
    preferred
}

fn main() -> Result<()> {
    // Enforce single instance: if XChain is already running (even hidden in tray), wake it & exit!
    let Some(guard) = SingleInstanceGuard::acquire_or_wake_existing() else {
        return Ok(());
    };
    let single_instance = Rc::new(RefCell::new(Some(guard)));

    // Crash-safe panic hook: always restore Windows system proxy so user never loses internet!
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = current_platform().set_system_proxy(false, "127.0.0.1", 7890);
        default_hook(info);
    }));

    tracing_subscriber::fmt()
        .with_env_filter("ferrum_desktop=info,ferrum_core=info")
        .init();

    // Lightweight 2-thread async runtime (saves ~15-30MB vs default CPU-count worker pool!)
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?,
    );
    let _rt_guard = rt.enter();
    let paths = AppPaths::resolve()?;
    let mut settings = paths.load_settings();
    let platform = Arc::new(current_platform());

    // Auto-avoid port conflicts if another proxy (e.g. Clash Party) already occupies 7890 / 9090
    let orig_port = settings.mixed_port;
    let active_port = find_free_port(orig_port, 17890);
    let port_shifted = active_port != orig_port;
    settings.mixed_port = active_port;

    let ctrl_port = settings
        .controller_addr
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(9090);
    let active_ctrl_port = find_free_port(ctrl_port, 19090);
    settings.controller_addr = format!("127.0.0.1:{active_ctrl_port}");

    let mihomo_bin = paths.find_mihomo_binary(settings.mihomo_binary_path.as_deref());
    let has_mihomo = mihomo_bin.is_some();
    let mihomo_proc = Arc::new(Mutex::new(MihomoProcess::new()));
    let connected_flag = Arc::new(AtomicBool::new(false));
    let client = MihomoClient::new(&settings.controller_addr, &settings.controller_secret);

    let (ui_tx, ui_rx) = mpsc::unbounded_channel::<UiEvent>();
    let ui_rx = Rc::new(RefCell::new(ui_rx));

    // Channels for live Mihomo WebSocket + stderr telemetry
    let (traffic_tx, traffic_rx) = mpsc::channel::<TrafficTick>(32);
    let (log_tx, log_rx) = mpsc::channel::<LogEntry>(64);
    let traffic_rx = Rc::new(RefCell::new(traffic_rx));
    let log_rx = Rc::new(RefCell::new(log_rx));

    // Do NOT auto-start proxy on launch — wait for user to click the Power Orb!
    let mut initial_logs = vec![
        LogEntry {
            time: Local::now().format("%H:%M:%S").to_string(),
            level: "INFO".into(),
            payload: if let Some(bin) = &mihomo_bin {
                format!("Mihomo 内核已就绪（待机）: {}", bin.display())
            } else {
                "未检测到 mihomo.exe，请在「设置」页一键下载内核".into()
            },
        },
        LogEntry {
            time: Local::now().format("%H:%M:%S").to_string(),
            level: "INFO".into(),
            payload: format!(
                "待机端口: 127.0.0.1:{} · 控制 API: {}（点击左侧电源按钮启动代理）",
                settings.mixed_port, settings.controller_addr
            ),
        },
    ];
    if port_shifted {
        initial_logs.push(LogEntry {
            time: Local::now().format("%H:%M:%S").to_string(),
            level: "WARN".into(),
            payload: format!(
                "原端口 {orig_port} 已被其他程序占用，已自动预留空闲端口 {}",
                settings.mixed_port
            ),
        });
    }

    let state = Rc::new(RefCell::new(AppState {
        paths,
        settings: settings.clone(),
        connected: false,
        started_at: Instant::now(),
        has_mihomo,
        real_groups: Vec::new(),
        expanded_groups: HashSet::new(),
        nodes_map: HashMap::new(),
        demo_nodes: if has_mihomo { Vec::new() } else { make_demo_nodes() },
        active_group_idx: 0,
        active_node_name: if has_mihomo { "未导入订阅".into() } else { "香港 IEPL 01".into() },
        prev_node_name: String::new(),
        prev_connected: false,
        map_transition: 1.0,
        search_query: String::new(),
        sort_by_ping: false,
        rule_search: String::new(),
        scanned_apps: Vec::new(),
        app_scan_query: String::new(),
        selected_app_exes: HashSet::new(),
        web_rules_model: Rc::new(VecModel::default()),
        apps_model: Rc::new(VecModel::default()),
        conn_search: String::new(),
        latest_connections: Vec::new(),
        log_level_filter: 0,
        down_hist: vec![0.0; 24],
        up_hist: vec![0.0; 24],
        logs: initial_logs,
        phase: 0.0,
    }));

    let ui = MainWindow::new()?;
    ui.set_is_macos(
        cfg!(target_os = "macos")
            || std::env::var("XCHAIN_PREVIEW_MACOS").as_deref() == Ok("1"),
    );
    let stream_handles: StreamHandles = Arc::new(StdMutex::new(Vec::new()));
    let window_visible = Rc::new(Cell::new(true));
    {
        let mut st = state.borrow_mut();
        let sys_dark = platform.is_system_dark_mode();
        st.settings.dark_mode = st.settings.resolve_dark(sys_dark);
        ui.set_theme_mode(st.settings.theme_mode.to_index());
        ui.set_dark_mode(st.settings.dark_mode);
        ui.set_grad_preset(st.settings.gradient_preset);
        // Migrate legacy Direct mode -> Rule mode so UI switcher is always cleanly selected (0=Rule, 1=Global)
        if st.settings.routing_mode == RoutingMode::Direct {
            st.settings.routing_mode = RoutingMode::Rule;
            let _ = st.paths.save_settings(&st.settings);
        }
        ui.set_routing_mode(st.settings.routing_mode.to_index());
        ui.set_custom_rules(ModelRc::from(st.web_rules_model.clone()));
        ui.set_scanned_apps(ModelRc::from(st.apps_model.clone()));
        ui.set_tun_enabled(st.settings.tun_enabled);
        ui.set_sniffer_enabled(st.settings.sniffer_enabled);
        ui.set_system_proxy(st.settings.system_proxy);
        ui.set_allow_lan(st.settings.allow_lan);
        ui.set_auto_start(st.settings.auto_start);
        ui.set_mixed_port(st.settings.mixed_port as i32);
        ui.set_port_input(st.settings.mixed_port.to_string().into());
        ui.set_speedtest_url_input(st.settings.speedtest_url.clone().into());
        ui.set_unified_delay(st.settings.unified_delay);
        ui.set_tcp_concurrent(st.settings.tcp_concurrent);
        ui.set_disable_ipv6(st.settings.disable_ipv6);
        ui.set_block_quic(st.settings.block_quic);
        ui.set_core_status_text(
            if st.has_mihomo {
                "代理引擎已就绪（待机）"
            } else {
                "未安装代理引擎（点击右侧「下载内核」自动配置）"
            }
            .into(),
        );
        ui.set_connected(false);
        ui.set_status_line(
            if st.settings.profiles.is_empty() {
                "未连接 · 请先导入订阅"
            } else {
                "未连接 · 点击按钮启动"
            }
            .into(),
        );
        if st.has_mihomo && !st.settings.profiles.is_empty() {
            sync_local_profile_nodes(&ui, &mut st);
        } else {
            refresh_group_pills(&ui, &st);
            refresh_node_list(&ui, &mut st);
        }
        refresh_custom_rules(&ui, &st);
        refresh_profiles(&ui, &st);
        refresh_logs(&ui, &st);
        ui.set_spinner_image(canvas::render_spinner(0.0, st.settings.dark_mode, false));
        ui.set_spinner_white_image(canvas::render_spinner(0.0, st.settings.dark_mode, true));
        ui.set_wave_image(canvas::render_traffic_wave(
            &st.down_hist,
            &st.up_hist,
            st.settings.gradient_preset,
            st.connected,
        ));
        ui.set_chart_image(canvas::render_throughput_chart(
            &st.down_hist,
            &st.up_hist,
            st.settings.gradient_preset,
            st.settings.dark_mode,
        ));

        // Auto-connect on launch if user had proxy enabled last time (and a profile exists)!
        if st.has_mihomo && !st.settings.profiles.is_empty() && st.settings.auto_connect {
            if let Some(bin) = st
                .paths
                .find_mihomo_binary(st.settings.mihomo_binary_path.as_deref())
            {
                if let Ok(cfg) = build_runtime_config(&st.paths, &st.settings) {
                    st.connected = true;
                    st.started_at = Instant::now();
                    connected_flag.store(true, Ordering::SeqCst);
                    ui.set_connected(true);
                    ui.set_core_status_text("代理引擎运行中".into());
                    ui.set_status_line("已连接 · 00:00:00".into());

                    if st.settings.system_proxy {
                        let _ = platform.set_system_proxy(true, "127.0.0.1", st.settings.mixed_port);
                    }

                    let workdir = st.paths.root.clone();
                    let p = mihomo_proc.clone();
                    let cc = client.clone();
                    let tx = ui_tx.clone();
                    let ttx = traffic_tx.clone();
                    let ltx = log_tx.clone();
                    let sh = stream_handles.clone();
                    let saved_nodes = st.settings.selected_nodes.clone();
                    let probe_url = st.settings.speedtest_url.clone();
                    rt.spawn(async move {
                        if p.lock()
                            .await
                            .start_with_logs(&bin, &workdir, &cfg, Some(ltx.clone()))
                            .is_ok()
                        {
                            if let Some(ver) = cc.wait_until_ready(4000).await {
                                let _ = tx.send(UiEvent::Log(
                                    "INFO".into(),
                                    format!("已自动启动 Mihomo 内核 ({ver})"),
                                ));
                            }
                            for (g, n) in &saved_nodes {
                                let _ = cc.select_proxy(g, n).await;
                            }
                            sync_global_group(&cc, None).await;
                            restart_streams(&sh, &cc, ttx, ltx);
                            if let Ok(snap) = cc.get_proxies_snapshot().await {
                                let probe_target = snap
                                    .groups
                                    .first()
                                    .map(|g| g.now.clone())
                                    .filter(|n| snap.nodes.contains_key(n))
                                    .or_else(|| snap.nodes.keys().next().cloned());
                                let _ = tx.send(UiEvent::ProxiesLoaded(snap));
                                if let Some(target) = probe_target {
                                    if let Ok(ms) = cc.test_delay(&target, &probe_url).await {
                                        let _ = tx.send(UiEvent::LiveDelayUpdated(target, ms));
                                    }
                                }
                            }
                        }
                    });
                }
            }
        }
    }

    // Create Windows System Tray Icon (live-synced to connected state, Rule/Global mode & TUN!)
    let (init_connected, init_mode, init_tun) = {
        let st = state.borrow();
        (st.connected, st.settings.routing_mode, st.settings.tun_enabled)
    };
    let tray_handle = tray::create_system_tray(init_connected, init_mode, init_tun).ok();
    let last_tray_sync = Rc::new(RefCell::new((init_connected, init_mode, init_tun)));

    // ---- Callbacks ----
    // 1. Toggle Power (Real Start / Stop of Mihomo + Windows System Proxy + WS Telemetry)
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let plat = platform.clone();
        let proc_ref = mihomo_proc.clone();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        let t_tx = traffic_tx.clone();
        let l_tx = log_tx.clone();
        let sh_ref = stream_handles.clone();
        let conn_flag = connected_flag.clone();
        ui.on_toggle_power(move || {
            let mut st = st_ref.borrow_mut();
            // Refuse to start proxy if no real subscription profile has been imported yet!
            if !st.connected && st.has_mihomo && st.settings.profiles.is_empty() {
                st.push_log("WARN", "未导入任何订阅配置，请先在「订阅」页导入或新建配置");
                if let Some(w) = ui_weak.upgrade() {
                    w.set_connected(false);
                    w.set_import_modal_open(true);
                    show_toast(&w, "请先导入或新建订阅配置，再启动代理");
                    refresh_logs(&w, &st);
                }
                return;
            }
            st.prev_connected = st.connected;
            st.connected = !st.connected;
            let on = st.connected;
            st.map_transition = 0.0;
            st.settings.auto_connect = on;
            let _ = st.paths.save_settings(&st.settings);
            conn_flag.store(on, Ordering::SeqCst);
            if on {
                st.started_at = Instant::now();
            }
            if st.has_mihomo {
                let port = st.settings.mixed_port;
                let sys_proxy = st.settings.system_proxy;
                if on {
                    if let Some(bin) =
                        st.paths.find_mihomo_binary(st.settings.mihomo_binary_path.as_deref())
                    {
                        if let Ok(cfg) = build_runtime_config(&st.paths, &st.settings) {
                            let workdir = st.paths.root.clone();
                            let p = proc_ref.clone();
                            let cc = c.clone();
                            let tx = u_tx.clone();
                            let ttx = t_tx.clone();
                            let ltx = l_tx.clone();
                            let sh = sh_ref.clone();
                            let saved_nodes = st.settings.selected_nodes.clone();
                            let probe_url = st.settings.speedtest_url.clone();
                            rt_ref.spawn(async move {
                                if p.lock()
                                    .await
                                    .start_with_logs(&bin, &workdir, &cfg, Some(ltx.clone()))
                                    .is_ok()
                                {
                                    if let Some(ver) = cc.wait_until_ready(4000).await {
                                        let _ = tx.send(UiEvent::Log(
                                            "INFO".into(),
                                            format!("Mihomo 内核已启动 ({ver})"),
                                        ));
                                    }
                                    for (g, n) in &saved_nodes {
                                        let _ = cc.select_proxy(g, n).await;
                                    }
                                    sync_global_group(&cc, None).await;
                                    restart_streams(&sh, &cc, ttx, ltx);
                                    if let Ok(snap) = cc.get_proxies_snapshot().await {
                                        let probe_target = snap
                                            .groups
                                            .first()
                                            .map(|g| g.now.clone())
                                            .filter(|n| snap.nodes.contains_key(n))
                                            .or_else(|| snap.nodes.keys().next().cloned());
                                        let _ = tx.send(UiEvent::ProxiesLoaded(snap));
                                        if let Some(target) = probe_target {
                                            if let Ok(ms) = cc.test_delay(&target, &probe_url).await {
                                                let _ = tx.send(UiEvent::LiveDelayUpdated(target, ms));
                                            }
                                        }
                                    }
                                }
                            });
                        }
                    }
                    if sys_proxy {
                        let _ = plat.set_system_proxy(true, "127.0.0.1", port);
                    }
                } else {
                    stop_streams(&sh_ref);
                    let p = proc_ref.clone();
                    rt_ref.spawn(async move {
                        p.lock().await.stop();
                    });
                    let _ = plat.set_system_proxy(false, "127.0.0.1", port);
                }
            }
            st.push_log("INFO", if on { "代理已启动" } else { "代理已停止" });
            if let Some(w) = ui_weak.upgrade() {
                w.set_connected(on);
                let node_name = w.get_active_node_name().to_string();
                st.prev_node_name = node_name.clone();
                // Trigger Frame 0 of the dramatic full-globe -> route zoom-in / zoom-out camera burst immediately!
                st.map_transition = 0.05;
                w.set_map_image(canvas::render_dot_world_map(
                    st.phase,
                    &node_name,
                    &st.prev_node_name,
                    st.map_transition,
                    on,
                    st.prev_connected,
                    st.settings.dark_mode,
                    st.settings.gradient_preset,
                ));
                if st.has_mihomo {
                    w.set_core_status_text(
                        if on {
                            "代理引擎运行中"
                        } else {
                            "代理引擎已就绪（待机）"
                        }
                        .into(),
                    );
                }
                refresh_logs(&w, &st);
            }
        });
    }

    // 2. Routing Mode (hot-reloads mode-aware DNS + syncs GLOBAL group whenever switching Rule <-> Global!)
    {
        let st_ref = state.clone();
        let c = client.clone();
        let rt_ref = rt.clone();
        ui.on_mode_changed(move |idx| {
            let mut st = st_ref.borrow_mut();
            let mode = if idx == 1 {
                RoutingMode::Global
            } else {
                RoutingMode::Rule
            };
            st.settings.routing_mode = mode;
            let _ = st.paths.save_settings(&st.settings);
            if st.has_mihomo && st.connected {
                let cc = c.clone();
                let paths = st.paths.clone();
                let settings = st.settings.clone();
                let saved_nodes = st.settings.selected_nodes.clone();
                let preferred = if mode == RoutingMode::Global {
                    st.resolve_active_real_node()
                } else {
                    None
                };
                rt_ref.spawn(async move {
                    // Rebuild & hot-reload runtime.yaml so Rule mode uses 5ms CN DoH + GEOSITE:cn while
                    // Global mode switches cleanly to pure overseas DoH + remote CDN edge resolution!
                    if let Ok(cfg) = build_runtime_config(&paths, &settings) {
                        let _ = cc.reload_config(&cfg).await;
                        for (g, n) in &saved_nodes {
                            let _ = cc.select_proxy(g, n).await;
                        }
                    }
                    if mode == RoutingMode::Global {
                        sync_global_group(&cc, preferred).await;
                    }
                    let _ = cc.patch_mode(mode).await;
                });
            }
        });
    }

    // 3. TUN (with Windows UAC Elevation Check) & Sniffer Toggle
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let c = client.clone();
        let rt_ref = rt.clone();
        let plat = platform.clone();
        let proc_ref = mihomo_proc.clone();
        let si_ref = single_instance.clone();
        ui.on_tun_toggled(move |enable| {
            let mut st = st_ref.borrow_mut();
            if enable && !plat.is_elevated() {
                st.settings.tun_enabled = true;
                let _ = st.paths.save_settings(&st.settings);
                // Release single-instance mutex BEFORE launching elevated process so it takes over smoothly!
                si_ref.borrow_mut().take();
                match plat.relaunch_as_admin() {
                    Ok(()) => {
                        let port = st.settings.mixed_port;
                        let _ = plat.set_system_proxy(false, "127.0.0.1", port);
                        rt_ref.block_on(async {
                            proc_ref.lock().await.stop();
                        });
                        let _ = slint::quit_event_loop();
                        return;
                    }
                    Err(err) => {
                        *si_ref.borrow_mut() = SingleInstanceGuard::acquire_or_wake_existing();
                        st.settings.tun_enabled = false;
                        let _ = st.paths.save_settings(&st.settings);
                        st.push_log("WARN", format!("开启 TUN 需要管理员权限：{err}"));
                        if let Some(w) = ui_weak.upgrade() {
                            w.set_tun_enabled(false);
                            refresh_logs(&w, &st);
                        }
                        return;
                    }
                }
            }
            st.settings.tun_enabled = enable;
            let _ = st.paths.save_settings(&st.settings);
            if st.has_mihomo {
                let cc = c.clone();
                rt_ref.spawn(async move {
                    let _ = cc.patch_tun(enable).await;
                });
            }
            st.push_log(
                "INFO",
                if enable {
                    "TUN 虚拟网卡已开启"
                } else {
                    "TUN 虚拟网卡已关闭"
                },
            );
            if let Some(w) = ui_weak.upgrade() {
                refresh_logs(&w, &st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let c = client.clone();
        let rt_ref = rt.clone();
        ui.on_sniffer_toggled(move |enable| {
            let mut st = st_ref.borrow_mut();
            st.settings.sniffer_enabled = enable;
            let _ = st.paths.save_settings(&st.settings);
            if st.has_mihomo {
                let cc = c.clone();
                rt_ref.spawn(async move {
                    let _ = cc.patch_sniffer(enable).await;
                });
            }
            st.push_log(
                "INFO",
                if enable {
                    "域名嗅探 (Sniffer) 已开启"
                } else {
                    "域名嗅探 (Sniffer) 已关闭"
                },
            );
            if let Some(w) = ui_weak.upgrade() {
                refresh_logs(&w, &st);
            }
        });
    }

    // 3b. Custom Override Rules (Beginner-Friendly Domain & Process Rules)
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_add_custom_rule(move |kind_idx, raw_target, action_idx| {
            let kind = if kind_idx == 1 { "process" } else { "domain" };
            let mut target = raw_target.trim().to_string();
            if kind == "domain" {
                // Auto-clean pasted URLs like https://chat.openai.com/c/123 -> chat.openai.com
                target = target
                    .trim_start_matches("https://")
                    .trim_start_matches("http://")
                    .split('/')
                    .next()
                    .unwrap_or("")
                    .split(':')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
            }
            if target.is_empty() {
                return;
            }
            let action = match action_idx {
                1 => "direct",
                2 => "reject",
                _ => "proxy",
            };
            let mut st = st_ref.borrow_mut();
            if let Some(existing) = st
                .settings
                .custom_rules
                .iter_mut()
                .find(|r| r.kind == kind && r.target.eq_ignore_ascii_case(&target))
            {
                existing.action = action.to_string();
                existing.enabled = true;
            } else {
                st.settings.custom_rules.insert(
                    0,
                    CustomRule {
                        id: format!("rule_{}", Local::now().timestamp_millis()),
                        kind: kind.to_string(),
                        target: target.clone(),
                        action: action.to_string(),
                        enabled: true,
                    },
                );
            }
            let _ = st.paths.save_settings(&st.settings);
            let act_cn = match action {
                "direct" => "直连",
                "reject" => "拦截",
                _ => "走代理",
            };
            st.push_log("INFO", format!("已添加覆写规则: {target} -> {act_cn}"));
            if st.has_mihomo {
                spawn_reload_and_fetch_proxies(
                    &rt_ref,
                    c.clone(),
                    st.paths.clone(),
                    st.settings.clone(),
                    u_tx.clone(),
                );
            }
            if let Some(w) = ui_weak.upgrade() {
                refresh_custom_rules(&w, &st);
                refresh_logs(&w, &st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_toggle_custom_rule(move |id, enabled| {
            let id_str = id.to_string();
            let mut st = st_ref.borrow_mut();
            if let Some(r) = st.settings.custom_rules.iter_mut().find(|r| r.id == id_str) {
                r.enabled = enabled;
                let _ = st.paths.save_settings(&st.settings);
                // Update ONLY this single row in-place so ToggleSwitch preserves its 180ms slide animation!
                for i in 0..st.web_rules_model.row_count() {
                    if let Some(mut row) = st.web_rules_model.row_data(i) {
                        if row.id.as_str() == id_str {
                            row.enabled = enabled;
                            st.web_rules_model.set_row_data(i, row);
                            break;
                        }
                    }
                }
                if st.has_mihomo {
                    spawn_reload_and_fetch_proxies(
                        &rt_ref,
                        c.clone(),
                        st.paths.clone(),
                        st.settings.clone(),
                        u_tx.clone(),
                    );
                }
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_set_web_rule_action(move |id, action_idx| {
            let id_str = id.to_string();
            let action = match action_idx {
                1 => "direct",
                2 => "reject",
                _ => "proxy",
            };
            let mut st = st_ref.borrow_mut();
            if let Some(r) = st.settings.custom_rules.iter_mut().find(|r| r.id == id_str) {
                r.action = action.to_string();
                let target_name = r.target.clone();
                let _ = st.paths.save_settings(&st.settings);
                for i in 0..st.web_rules_model.row_count() {
                    if let Some(mut row) = st.web_rules_model.row_data(i) {
                        if row.id.as_str() == id_str {
                            row.action = action.into();
                            row.action_label = rule_action_label(action).into();
                            st.web_rules_model.set_row_data(i, row);
                            break;
                        }
                    }
                }
                st.push_log(
                    "INFO",
                    format!("已更新网页规则: {target_name} -> {}", rule_action_label(action)),
                );
                if st.has_mihomo {
                    spawn_reload_and_fetch_proxies(
                        &rt_ref,
                        c.clone(),
                        st.paths.clone(),
                        st.settings.clone(),
                        u_tx.clone(),
                    );
                }
                if let Some(w) = ui_weak.upgrade() {
                    refresh_logs(&w, &st);
                    show_toast(&w, &format!("{target_name} 已设为「{}」", rule_action_label(action)));
                }
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_delete_custom_rule(move |id| {
            let id_str = id.to_string();
            let mut st = st_ref.borrow_mut();
            let before = st.settings.custom_rules.len();
            st.settings.custom_rules.retain(|r| r.id != id_str);
            if st.settings.custom_rules.len() != before {
                let _ = st.paths.save_settings(&st.settings);
                if st.has_mihomo {
                    spawn_reload_and_fetch_proxies(
                        &rt_ref,
                        c.clone(),
                        st.paths.clone(),
                        st.settings.clone(),
                        u_tx.clone(),
                    );
                }
                if let Some(w) = ui_weak.upgrade() {
                    refresh_custom_rules(&w, &st);
                }
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_rule_search_changed(move |q| {
            let mut st = st_ref.borrow_mut();
            st.rule_search = q.to_string();
            if let Some(w) = ui_weak.upgrade() {
                refresh_custom_rules(&w, &st);
            }
        });
    }
    {
        let rt_ref = rt.clone();
        let u_tx = ui_tx.clone();
        ui.on_scan_apps(move || {
            let tx = u_tx.clone();
            rt_ref.spawn_blocking(move || {
                let list = scan_local_apps();
                let _ = tx.send(UiEvent::AppsScanned(list));
            });
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_app_scan_query_changed(move |q| {
            let mut st = st_ref.borrow_mut();
            st.app_scan_query = q.to_string();
            if let Some(w) = ui_weak.upgrade() {
                refresh_scanned_apps(&w, &st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_set_app_rule_mode(move |exe, mode_idx| {
            let exe_str = exe.trim().to_string();
            if exe_str.is_empty() {
                return;
            }
            let exe_low = exe_str.to_lowercase();
            let mut st = st_ref.borrow_mut();
            let action_opt = match mode_idx {
                1 => Some("proxy"),
                2 => Some("direct"),
                3 => Some("reject"),
                _ => None,
            };
            if let Some(act) = action_opt {
                if let Some(existing) = st
                    .settings
                    .custom_rules
                    .iter_mut()
                    .find(|r| r.kind == "process" && r.target.eq_ignore_ascii_case(&exe_str))
                {
                    existing.action = act.to_string();
                    existing.enabled = true;
                } else {
                    let rule_seq = st.settings.custom_rules.len();
                    st.settings.custom_rules.insert(
                        0,
                        CustomRule {
                            id: format!("rule_{}_{}", Local::now().timestamp_millis(), rule_seq),
                            kind: "process".to_string(),
                            target: exe_str.clone(),
                            action: act.to_string(),
                            enabled: true,
                        },
                    );
                }
            } else {
                st.settings
                    .custom_rules
                    .retain(|r| !(r.kind == "process" && r.target.eq_ignore_ascii_case(&exe_str)));
            }
            let _ = st.paths.save_settings(&st.settings);

            let (new_idx, new_label) = app_mode_from_action(action_opt);
            // Update row in-place so scroll position never jumps!
            for i in 0..st.apps_model.row_count() {
                if let Some(mut row) = st.apps_model.row_data(i) {
                    if row.exe_name.to_lowercase() == exe_low {
                        row.mode_idx = new_idx;
                        row.mode_label = new_label.into();
                        st.apps_model.set_row_data(i, row);
                        break;
                    }
                }
            }
            let app_total = st
                .settings
                .custom_rules
                .iter()
                .filter(|r| r.kind == "process" && r.enabled)
                .count() as i32;
            st.push_log("INFO", format!("应用分流更新: {exe_str} -> {new_label}"));
            if st.has_mihomo {
                spawn_reload_and_fetch_proxies(
                    &rt_ref,
                    c.clone(),
                    st.paths.clone(),
                    st.settings.clone(),
                    u_tx.clone(),
                );
            }
            if let Some(w) = ui_weak.upgrade() {
                w.set_app_rule_count(app_total);
                refresh_logs(&w, &st);
                show_toast(&w, &format!("{exe_str} 已设为「{new_label}」"));
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_app_selected(move |exe| {
            let exe_low = exe.trim().to_lowercase();
            let mut st = st_ref.borrow_mut();
            let now_sel = if st.selected_app_exes.contains(&exe_low) {
                st.selected_app_exes.remove(&exe_low);
                false
            } else {
                st.selected_app_exes.insert(exe_low.clone());
                true
            };
            for i in 0..st.apps_model.row_count() {
                if let Some(mut row) = st.apps_model.row_data(i) {
                    if row.exe_name.to_lowercase() == exe_low {
                        row.selected = now_sel;
                        st.apps_model.set_row_data(i, row);
                        break;
                    }
                }
            }
            if let Some(w) = ui_weak.upgrade() {
                w.set_selected_app_count(st.selected_app_exes.len() as i32);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_select_all_apps(move || {
            let mut st = st_ref.borrow_mut();
            let select_all = st.selected_app_exes.is_empty();
            if !select_all {
                st.selected_app_exes.clear();
            }
            for i in 0..st.apps_model.row_count() {
                if let Some(mut row) = st.apps_model.row_data(i) {
                    if select_all {
                        st.selected_app_exes.insert(row.exe_name.to_lowercase());
                    }
                    if row.selected != select_all {
                        row.selected = select_all;
                        st.apps_model.set_row_data(i, row);
                    }
                }
            }
            if let Some(w) = ui_weak.upgrade() {
                w.set_selected_app_count(st.selected_app_exes.len() as i32);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_clear_app_selection(move || {
            let mut st = st_ref.borrow_mut();
            st.selected_app_exes.clear();
            for i in 0..st.apps_model.row_count() {
                if let Some(mut row) = st.apps_model.row_data(i) {
                    if row.selected {
                        row.selected = false;
                        st.apps_model.set_row_data(i, row);
                    }
                }
            }
            if let Some(w) = ui_weak.upgrade() {
                w.set_selected_app_count(0);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_apply_batch_app_mode(move |mode_idx| {
            let mut st = st_ref.borrow_mut();
            if st.selected_app_exes.is_empty() {
                return;
            }
            let action_opt = match mode_idx {
                1 => Some("proxy"),
                2 => Some("direct"),
                3 => Some("reject"),
                _ => None,
            };
            let (_, mode_label) = app_mode_from_action(action_opt);
            let selected_list: Vec<String> = st.selected_app_exes.iter().cloned().collect();
            let count = selected_list.len();

            // Resolve original casing from scanned_apps where available
            let mut casing_map: HashMap<String, String> = HashMap::new();
            for a in &st.scanned_apps {
                casing_map.insert(a.exe_name.to_lowercase(), a.exe_name.clone());
            }

            let base_ts = Local::now().timestamp_millis();
            for (idx, exe_low) in selected_list.iter().enumerate() {
                let exe_name = casing_map
                    .get(exe_low)
                    .cloned()
                    .unwrap_or_else(|| exe_low.clone());
                if let Some(act) = action_opt {
                    if let Some(existing) = st
                        .settings
                        .custom_rules
                        .iter_mut()
                        .find(|r| r.kind == "process" && r.target.eq_ignore_ascii_case(&exe_name))
                    {
                        existing.action = act.to_string();
                        existing.enabled = true;
                    } else {
                        st.settings.custom_rules.insert(
                            0,
                            CustomRule {
                                id: format!("rule_{}_{}", base_ts, idx),
                                kind: "process".to_string(),
                                target: exe_name,
                                action: act.to_string(),
                                enabled: true,
                            },
                        );
                    }
                } else {
                    st.settings
                        .custom_rules
                        .retain(|r| !(r.kind == "process" && r.target.eq_ignore_ascii_case(&exe_name)));
                }
            }

            st.selected_app_exes.clear();
            let _ = st.paths.save_settings(&st.settings);
            st.push_log("INFO", format!("批量更新 {count} 个应用分流 -> {mode_label}"));
            if st.has_mihomo {
                spawn_reload_and_fetch_proxies(
                    &rt_ref,
                    c.clone(),
                    st.paths.clone(),
                    st.settings.clone(),
                    u_tx.clone(),
                );
            }
            if let Some(w) = ui_weak.upgrade() {
                refresh_scanned_apps(&w, &st);
                refresh_logs(&w, &st);
                show_toast(&w, &format!("已将 {count} 个应用批量设为「{mode_label}」"));
            }
        });
    }

    // 4. Windows System Proxy Toggle
    {
        let st_ref = state.clone();
        let plat = platform.clone();
        ui.on_sys_proxy_toggled(move |enable| {
            let mut st = st_ref.borrow_mut();
            st.settings.system_proxy = enable;
            let _ = st.paths.save_settings(&st.settings);
            if st.connected {
                let _ = plat.set_system_proxy(enable, "127.0.0.1", st.settings.mixed_port);
            }
        });
    }

    // 5. Allow LAN & Autostart
    {
        let st_ref = state.clone();
        let c = client.clone();
        let rt_ref = rt.clone();
        ui.on_allow_lan_toggled(move |enable| {
            let mut st = st_ref.borrow_mut();
            st.settings.allow_lan = enable;
            let _ = st.paths.save_settings(&st.settings);
            if st.has_mihomo {
                let cc = c.clone();
                rt_ref.spawn(async move {
                    let _ = cc.patch_allow_lan(enable).await;
                });
            }
        });
    }
    {
        let st_ref = state.clone();
        let plat = platform.clone();
        ui.on_auto_start_toggled(move |enable| {
            let mut st = st_ref.borrow_mut();
            st.settings.auto_start = enable;
            let _ = st.paths.save_settings(&st.settings);
            let _ = plat.set_autostart(enable, "XChain");
        });
    }

    // 6. Accordion Expand/Collapse, Per-Group Node Selection & Per-Group Speedtest
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_group_expand(move |grp_name| {
            let mut st = st_ref.borrow_mut();
            let key = grp_name.to_string();
            let now_expanded = if st.expanded_groups.contains(&key) {
                st.expanded_groups.remove(&key);
                false
            } else {
                st.expanded_groups.insert(key.clone());
                true
            };
            // Mutate ONLY the toggled row in-place so Slint keeps the widget alive and plays smooth height + chevron animations!
            if let Some(w) = ui_weak.upgrade() {
                let model = w.get_proxy_groups();
                let mut updated_in_place = false;
                for i in 0..model.row_count() {
                    if let Some(mut row) = model.row_data(i) {
                        if row.name.as_str() == key {
                            row.expanded = now_expanded;
                            model.set_row_data(i, row);
                            updated_in_place = true;
                            break;
                        }
                    }
                }
                if !updated_in_place {
                    refresh_node_list(&w, &mut st);
                }
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let c = client.clone();
        let rt_ref = rt.clone();
        let u_tx = ui_tx.clone();
        ui.on_group_node_selected(move |grp_name, node_name| {
            let mut st = st_ref.borrow_mut();
            let g = grp_name.to_string();
            let n = node_name.to_string();
            if let Some(grp) = st.real_groups.iter_mut().find(|x| x.name == g) {
                grp.now = n.clone();
            } else {
                st.active_node_name = n.clone();
            }
            // Persist selected node per policy group so restarts always remember your choice!
            st.settings.selected_nodes.insert(g.clone(), n.clone());
            let _ = st.paths.save_settings(&st.settings);
            if st.has_mihomo && st.connected {
                let cc = c.clone();
                let gg = g.clone();
                let nn = n.clone();
                let resolved = st.resolve_active_real_node().or_else(|| Some(n.clone()));
                let probe_url = st.settings.speedtest_url.clone();
                let tx = u_tx.clone();
                rt_ref.spawn(async move {
                    let _ = cc.select_proxy(&gg, &nn).await;
                    sync_global_group(&cc, resolved.clone()).await;
                    if let Some(target) = resolved {
                        if let Ok(ms) = cc.test_delay(&target, &probe_url).await {
                            let _ = tx.send(UiEvent::LiveDelayUpdated(target, ms));
                        }
                    }
                });
            }
            if let Some(w) = ui_weak.upgrade() {
                refresh_node_list(&w, &mut st);
                show_toast(&w, format!("已切换 {g} → {n}"));
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let c = client.clone();
        let rt_ref = rt.clone();
        let u_tx = ui_tx.clone();
        let proc_ref = mihomo_proc.clone();
        let conn_flag = connected_flag.clone();
        ui.on_group_speedtest(move |grp_name| {
            let Some(w) = ui_weak.upgrade() else { return };
            let g = grp_name.to_string();
            let (has_core, paths, settings, names) = {
                let st = st_ref.borrow();
                let list: Vec<String> = st
                    .real_groups
                    .iter()
                    .find(|x| x.name == g)
                    .map(|x| {
                        x.all
                            .iter()
                            .filter(|n| !matches!(n.as_str(), "DIRECT" | "REJECT"))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                (st.has_mihomo, st.paths.clone(), st.settings.clone(), list)
            };
            if names.is_empty() {
                show_toast(&w, "该分组内暂无可测速节点");
                return;
            }
            w.set_ping_testing(true);
            show_toast(&w, format!("正在测速 {g}（{} 个节点）...", names.len()));
            if has_core {
                spawn_speedtest_task(
                    &rt_ref,
                    c.clone(),
                    proc_ref.clone(),
                    conn_flag.clone(),
                    paths,
                    settings,
                    names,
                    u_tx.clone(),
                );
            }
        });
    }
    // Legacy single node-selected fallback
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let c = client.clone();
        let rt_ref = rt.clone();
        ui.on_node_selected(move |name| {
            let mut st = st_ref.borrow_mut();
            let node_name = name.to_string();
            let grp = st.current_group_name();
            if !st.real_groups.is_empty() {
                let idx = st.active_group_idx.min(st.real_groups.len() - 1);
                st.real_groups[idx].now = node_name.clone();
            } else {
                st.active_node_name = node_name.clone();
            }
            if st.has_mihomo {
                let cc = c.clone();
                let n = node_name.clone();
                let resolved = st.resolve_active_real_node().or_else(|| Some(node_name.clone()));
                rt_ref.spawn(async move {
                    let _ = cc.select_proxy(&grp, &n).await;
                    sync_global_group(&cc, resolved).await;
                });
            }
            if let Some(w) = ui_weak.upgrade() {
                refresh_node_list(&w, &mut st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_group_changed(move |g| {
            let mut st = st_ref.borrow_mut();
            st.active_group_idx = g.max(0) as usize;
            if let Some(w) = ui_weak.upgrade() {
                refresh_node_list(&w, &mut st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_search_changed(move |q| {
            let mut st = st_ref.borrow_mut();
            st.search_query = q.to_string();
            if let Some(w) = ui_weak.upgrade() {
                refresh_node_list(&w, &mut st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_sort_ping_toggled(move |sorted| {
            let mut st = st_ref.borrow_mut();
            st.sort_by_ping = sorted;
            if let Some(w) = ui_weak.upgrade() {
                refresh_node_list(&w, &mut st);
            }
        });
    }

    // 7. Concurrent Speedtest (Works both when connected AND in standby without touching system proxy!)
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let c = client.clone();
        let rt_ref = rt.clone();
        let u_tx = ui_tx.clone();
        let proc_ref = mihomo_proc.clone();
        let conn_flag = connected_flag.clone();
        ui.on_run_speedtest(move || {
            let Some(w) = ui_weak.upgrade() else { return };
            let (has_core, paths, settings, names) = {
                let st = st_ref.borrow();
                let mut uniq = HashSet::new();
                for grp in &st.real_groups {
                    for n in &grp.all {
                        if !matches!(n.as_str(), "DIRECT" | "REJECT") {
                            uniq.insert(n.clone());
                        }
                    }
                }
                if uniq.is_empty() {
                    for n in &st.demo_nodes {
                        uniq.insert(n.name.clone());
                    }
                }
                (
                    st.has_mihomo,
                    st.paths.clone(),
                    st.settings.clone(),
                    uniq.into_iter().collect::<Vec<String>>(),
                )
            };

            if names.is_empty() {
                show_toast(&w, "暂无可测速节点，请先导入订阅");
                return;
            }
            w.set_ping_testing(true);
            show_toast(&w, format!("正在并发测速 {} 个节点...", names.len()));

            if has_core {
                spawn_speedtest_task(
                    &rt_ref,
                    c.clone(),
                    proc_ref.clone(),
                    conn_flag.clone(),
                    paths,
                    settings,
                    names,
                    u_tx.clone(),
                );
            } else {
                let ui_w = ui_weak.clone();
                let st_c = st_ref.clone();
                Timer::single_shot(Duration::from_millis(380), move || {
                    let mut st = st_c.borrow_mut();
                    let seed = Local::now().timestamp_subsec_millis();
                    for (i, node) in st.demo_nodes.iter_mut().enumerate() {
                        let cur = node.delay_ms.unwrap_or(40) as i32;
                        let delta = (((seed as usize + i * 17) % 13) as i32) - 6;
                        node.delay_ms = Some((cur + delta).clamp(18, 220) as u32);
                    }
                    if let Some(win) = ui_w.upgrade() {
                        win.set_ping_testing(false);
                        refresh_node_list(&win, &mut st);
                    }
                });
            }
        });
    }

    // 8. Subscription Import, Update, Delete & Select
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let u_tx = ui_tx.clone();
        ui.on_import_profile(move |url| {
            let url_str = url.trim().to_string();
            if url_str.is_empty() {
                return;
            }
            let paths = st_ref.borrow().paths.clone();
            if let Some(w) = ui_weak.upgrade() {
                w.set_profile_busy(true);
                show_toast(&w, "正在拉取并解析订阅配置...");
            }
            let tx = u_tx.clone();
            rt_ref.spawn(async move {
                let res = import_subscription_url(&paths, &url_str, None)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx.send(UiEvent::ProfileImported(res));
            });
        });
    }
    {
        let st_ref = state.clone();
        let u_tx = ui_tx.clone();
        ui.on_import_local_file(move || {
            let paths = st_ref.borrow().paths.clone();
            let tx = u_tx.clone();
            std::thread::spawn(move || {
                #[cfg(windows)]
                {
                    use windows_sys::Win32::UI::Controls::Dialogs::{
                        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
                        OPENFILENAMEW,
                    };
                    let filter: Vec<u16> =
                        "订阅配置 (*.yaml;*.yml;*.txt)\0*.yaml;*.yml;*.txt\0所有文件 (*.*)\0*.*\0\0"
                            .encode_utf16()
                            .collect();
                    let title: Vec<u16> = "选择本地 Mihomo / Clash 配置文件\0"
                        .encode_utf16()
                        .collect();
                    let mut file_buf = vec![0u16; 1024];
                    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
                    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
                    ofn.lpstrFilter = filter.as_ptr();
                    ofn.lpstrFile = file_buf.as_mut_ptr();
                    ofn.nMaxFile = file_buf.len() as u32;
                    ofn.lpstrTitle = title.as_ptr();
                    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;

                    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
                    if ok != 0 {
                        let len = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
                        let chosen = String::from_utf16_lossy(&file_buf[..len]);
                        let res = import_local_yaml(&paths, std::path::Path::new(&chosen), None)
                            .map_err(|e| e.to_string());
                        let _ = tx.send(UiEvent::ProfileImported(res));
                    }
                }
                #[cfg(target_os = "macos")]
                {
                    if let Ok(out) = std::process::Command::new("osascript")
                        .args([
                            "-e",
                            r#"POSIX path of (choose file with prompt "选择 X链 订阅配置文件 (.yaml / .yml)" of type {"yaml", "yml", "txt"})"#,
                        ])
                        .output()
                    {
                        if out.status.success() {
                            let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
                            if !chosen.is_empty() {
                                let res =
                                    import_local_yaml(&paths, std::path::Path::new(&chosen), None)
                                        .map_err(|e| e.to_string());
                                let _ = tx.send(UiEvent::ProfileImported(res));
                            }
                        }
                    }
                }
            });
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_create_blank_profile(move || {
            if let Some(w) = ui_weak.upgrade() {
                let now = Local::now();
                let template = "# X链 (XChain) 订阅配置（支持直接粘贴 YAML 或节点链接）\nproxies: []\n\nproxy-groups:\n  - name: 节点选择\n    type: select\n    proxies:\n      - DIRECT\n\nrules:\n  - IP-CIDR,127.0.0.0/8,DIRECT,no-resolve\n  - IP-CIDR,192.168.0.0/16,DIRECT,no-resolve\n  - GEOIP,CN,DIRECT\n  - MATCH,节点选择\n";
                w.set_editor_profile_id("".into());
                w.set_editor_profile_name(format!("新建配置 {}", now.format("%m-%d %H:%M")).into());
                w.set_editor_profile_url("".into());
                w.set_editor_yaml_content(template.into());
                w.set_editor_error("".into());
                w.set_editor_modal_open(true);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_edit_profile(move |id| {
            let id_str = id.to_string();
            let st = st_ref.borrow();
            if let Some(prof) = st.settings.profiles.iter().find(|p| p.id == id_str) {
                let yaml_path = st.paths.profile_path(&prof.file_name);
                let content = std::fs::read_to_string(&yaml_path).unwrap_or_default();
                if let Some(w) = ui_weak.upgrade() {
                    w.set_editor_profile_id(prof.id.clone().into());
                    w.set_editor_profile_name(prof.name.clone().into());
                    w.set_editor_profile_url(prof.url.clone().unwrap_or_default().into());
                    w.set_editor_yaml_content(content.into());
                    w.set_editor_error("".into());
                    w.set_editor_modal_open(true);
                }
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_apply_speedtest_url(move |raw| {
            let trimmed = raw.trim().to_string();
            let final_url = if trimmed.is_empty() {
                "http://www.gstatic.com/generate_204".to_string()
            } else if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
                format!("https://{trimmed}")
            } else {
                trimmed
            };
            let mut st = st_ref.borrow_mut();
            st.settings.speedtest_url = final_url.clone();
            let _ = st.paths.save_settings(&st.settings);
            st.push_log("INFO", format!("测速地址已更新为: {final_url}"));
            if let Some(w) = ui_weak.upgrade() {
                w.set_speedtest_url_input(final_url.into());
                show_toast(&w, "测速地址已保存");
                refresh_logs(&w, &st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_unified_delay_toggled(move |enable| {
            let mut st = st_ref.borrow_mut();
            st.settings.unified_delay = enable;
            let _ = st.paths.save_settings(&st.settings);
            st.push_log(
                "INFO",
                if enable {
                    "已开启统一延迟（Unified Delay）"
                } else {
                    "已关闭统一延迟（包含首次握手耗时）"
                },
            );
            if st.has_mihomo && st.connected {
                spawn_reload_and_fetch_proxies(
                    &rt_ref,
                    c.clone(),
                    st.paths.clone(),
                    st.settings.clone(),
                    u_tx.clone(),
                );
            }
            if let Some(w) = ui_weak.upgrade() {
                show_toast(
                    &w,
                    if enable {
                        "已开启统一延迟"
                    } else {
                        "已关闭统一延迟"
                    },
                );
                refresh_logs(&w, &st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_tcp_concurrent_toggled(move |enable| {
            let mut st = st_ref.borrow_mut();
            st.settings.tcp_concurrent = enable;
            let _ = st.paths.save_settings(&st.settings);
            st.push_log(
                "INFO",
                if enable {
                    "已开启 TCP 并发提速（tcp-concurrent）"
                } else {
                    "已关闭 TCP 并发提速"
                },
            );
            if st.has_mihomo && st.connected {
                spawn_reload_and_fetch_proxies(
                    &rt_ref,
                    c.clone(),
                    st.paths.clone(),
                    st.settings.clone(),
                    u_tx.clone(),
                );
            }
            if let Some(w) = ui_weak.upgrade() {
                show_toast(&w, if enable { "已开启 TCP 并发提速" } else { "已关闭 TCP 并发提速" });
                refresh_logs(&w, &st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_disable_ipv6_toggled(move |enable| {
            let mut st = st_ref.borrow_mut();
            st.settings.disable_ipv6 = enable;
            let _ = st.paths.save_settings(&st.settings);
            st.push_log(
                "INFO",
                if enable {
                    "已禁用 IPv6 出口（纯 IPv4 模式）"
                } else {
                    "已恢复默认 IPv6 设置"
                },
            );
            if st.has_mihomo && st.connected {
                spawn_reload_and_fetch_proxies(
                    &rt_ref,
                    c.clone(),
                    st.paths.clone(),
                    st.settings.clone(),
                    u_tx.clone(),
                );
            }
            if let Some(w) = ui_weak.upgrade() {
                show_toast(&w, if enable { "已禁用 IPv6 防泄露" } else { "已恢复 IPv6 默认设置" });
                refresh_logs(&w, &st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_block_quic_toggled(move |enable| {
            let mut st = st_ref.borrow_mut();
            st.settings.block_quic = enable;
            let _ = st.paths.save_settings(&st.settings);
            st.push_log(
                "INFO",
                if enable {
                    "已开启屏蔽 QUIC（UDP 443 -> REJECT）"
                } else {
                    "已关闭屏蔽 QUIC"
                },
            );
            if st.has_mihomo && st.connected {
                spawn_reload_and_fetch_proxies(
                    &rt_ref,
                    c.clone(),
                    st.paths.clone(),
                    st.settings.clone(),
                    u_tx.clone(),
                );
            }
            if let Some(w) = ui_weak.upgrade() {
                show_toast(&w, if enable { "已开启屏蔽 QUIC (UDP 443)" } else { "已关闭屏蔽 QUIC" });
                refresh_logs(&w, &st);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_editor_find_step(move |delta| {
            let Some(w) = ui_weak.upgrade() else { return };
            let query = w.get_editor_search_query().to_string();
            let q = query.trim().to_lowercase();
            if q.is_empty() {
                w.set_editor_search_status("".into());
                w.set_editor_match_index(0);
                return;
            }
            let content = w.get_editor_yaml_content().to_string();
            let matched_lines: Vec<usize> = content
                .lines()
                .enumerate()
                .filter_map(|(idx, line)| {
                    if line.to_lowercase().contains(&q) {
                        Some(idx)
                    } else {
                        None
                    }
                })
                .collect();

            if matched_lines.is_empty() {
                w.set_editor_search_status("0 / 0".into());
                w.set_editor_match_index(0);
                return;
            }

            let total = matched_lines.len() as i32;
            let next_idx = if delta == 0 {
                0
            } else {
                (w.get_editor_match_index() + delta).rem_euclid(total)
            };
            w.set_editor_match_index(next_idx);
            let line_0 = matched_lines[next_idx as usize];
            w.set_editor_search_status(
                format!("{} / {} · 第 {} 行", next_idx + 1, total, line_0 + 1).into(),
            );
            // Smoothly scroll code block directly to the matched line (~15.5px per line at 12px Consolas)
            let target_y = -((line_0 as f32) * 15.5 - 48.0).max(0.0);
            w.set_editor_scroll_y(target_y);
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_validate_editor_yaml(move |content| {
            let Some(w) = ui_weak.upgrade() else { return };
            match validate_profile_syntax(content.as_str()) {
                Ok(n) => {
                    w.set_editor_error("".into());
                    w.set_editor_ok_text(format!("语法正常 · 已识别 {n} 个节点").into());
                }
                Err(msg) => {
                    w.set_editor_error(msg.into());
                    w.set_editor_ok_text("".into());
                }
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_save_edited_profile(move |id, name, raw_url, content| {
            let Some(w) = ui_weak.upgrade() else { return };
            let id_str = id.trim().to_string();
            let prof_name = if name.trim().is_empty() {
                format!("本地配置 {}", Local::now().format("%m-%d %H:%M"))
            } else {
                name.trim().to_string()
            };
            let trimmed_url = raw_url.trim().to_string();
            let prof_url = if trimmed_url.is_empty() {
                None
            } else {
                Some(trimmed_url)
            };
            let (normalized_yaml, node_count) = match normalize_subscription_content(content.as_str()) {
                Ok(v) => v,
                Err(err) => {
                    w.set_editor_error(format!("配置格式错误：{err}").into());
                    return;
                }
            };

            let mut st = st_ref.borrow_mut();
            let paths_clone = st.paths.clone();
            if id_str.is_empty() {
                let new_id = format!("local_{}", Local::now().timestamp_millis());
                let file_name = format!("{new_id}.yaml");
                let dest = paths_clone.profile_path(&file_name);
                if let Err(e) = std::fs::write(&dest, normalized_yaml) {
                    w.set_editor_error(format!("保存文件失败：{e}").into());
                    return;
                }
                let meta = ProfileMeta {
                    id: new_id.clone(),
                    name: prof_name.clone(),
                    url: prof_url,
                    file_name,
                    used_bytes: 0,
                    total_bytes: 0,
                    local_down_bytes: 0,
                    local_up_bytes: 0,
                    updated_at: Local::now().format("%m-%d %H:%M").to_string(),
                    node_count,
                };
                st.settings.active_profile_id = Some(new_id);
                st.settings.profiles.push(meta);
                st.push_log("INFO", format!("已新建并激活配置：{prof_name} ({node_count} 节点)"));
            } else if let Some(existing) = st.settings.profiles.iter_mut().find(|p| p.id == id_str) {
                let dest = paths_clone.profile_path(&existing.file_name);
                if let Err(e) = std::fs::write(&dest, normalized_yaml) {
                    w.set_editor_error(format!("保存文件失败：{e}").into());
                    return;
                }
                existing.name = prof_name.clone();
                existing.url = prof_url;
                existing.node_count = node_count;
                existing.updated_at = Local::now().format("%m-%d %H:%M").to_string();
                st.push_log("INFO", format!("已保存配置：{prof_name} ({node_count} 节点)"));
            }

            let _ = st.paths.save_settings(&st.settings);
            sync_local_profile_nodes(&w, &mut st);
            if st.has_mihomo && st.connected {
                spawn_reload_and_fetch_proxies(
                    &rt_ref,
                    c.clone(),
                    st.paths.clone(),
                    st.settings.clone(),
                    u_tx.clone(),
                );
            }
            refresh_profiles(&w, &st);
            refresh_logs(&w, &st);
            w.set_editor_error("".into());
            w.set_editor_modal_open(false);
            show_toast(&w, format!("已保存「{prof_name}」· 共 {node_count} 个节点"));
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let u_tx = ui_tx.clone();
        ui.on_update_profile(move |id| {
            let id_str = id.to_string();
            let (paths, target) = {
                let st = st_ref.borrow();
                let found = st.settings.profiles.iter().find(|p| p.id == id_str).cloned();
                (st.paths.clone(), found)
            };
            let Some(prof) = target else { return };
            if let Some(w) = ui_weak.upgrade() {
                w.set_profile_busy(true);
                show_toast(&w, format!("正在更新订阅：{}...", prof.name));
            }
            let tx = u_tx.clone();
            rt_ref.spawn(async move {
                let res = update_subscription_profile(&paths, &prof)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx.send(UiEvent::ProfileUpdated(res));
            });
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_delete_profile(move |id| {
            let id_str = id.to_string();
            let mut st = st_ref.borrow_mut();
            if let Some(pos) = st.settings.profiles.iter().position(|p| p.id == id_str) {
                let removed = st.settings.profiles.remove(pos);
                delete_subscription_profile(&st.paths, &removed);
                if st.settings.active_profile_id.as_deref() == Some(id_str.as_str()) {
                    st.settings.active_profile_id =
                        st.settings.profiles.first().map(|p| p.id.clone());
                }
                let _ = st.paths.save_settings(&st.settings);
                if st.has_mihomo && st.connected {
                    spawn_reload_and_fetch_proxies(
                        &rt_ref,
                        c.clone(),
                        st.paths.clone(),
                        st.settings.clone(),
                        u_tx.clone(),
                    );
                }
                if let Some(w) = ui_weak.upgrade() {
                    sync_local_profile_nodes(&w, &mut st);
                    refresh_profiles(&w, &st);
                    show_toast(&w, format!("已删除订阅：{}", removed.name));
                }
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let u_tx = ui_tx.clone();
        ui.on_select_profile(move |id| {
            let id_str = id.to_string();
            if id_str == "demo_1" {
                return;
            }
            let mut st = st_ref.borrow_mut();
            st.settings.active_profile_id = Some(id_str);
            let _ = st.paths.save_settings(&st.settings);
            if st.has_mihomo && st.connected {
                spawn_reload_and_fetch_proxies(
                    &rt_ref,
                    c.clone(),
                    st.paths.clone(),
                    st.settings.clone(),
                    u_tx.clone(),
                );
            }
            if let Some(w) = ui_weak.upgrade() {
                sync_local_profile_nodes(&w, &mut st);
                refresh_profiles(&w, &st);
                show_toast(&w, "已切换活动配置");
            }
        });
    }

    // 9. Connections Search & Close Single / All
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_conn_search_changed(move |q| {
            let mut st = st_ref.borrow_mut();
            st.conn_search = q.to_string();
            if let Some(w) = ui_weak.upgrade() {
                refresh_connections(&w, &st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let c = client.clone();
        let rt_ref = rt.clone();
        ui.on_close_connection(move |id| {
            let id_str = id.to_string();
            let mut st = st_ref.borrow_mut();
            st.latest_connections.retain(|item| item.id != id_str);
            if st.has_mihomo {
                let cc = c.clone();
                rt_ref.spawn(async move {
                    let _ = cc.close_connection(&id_str).await;
                });
            }
            if let Some(w) = ui_weak.upgrade() {
                w.set_active_conn_count(st.latest_connections.len() as i32);
                refresh_connections(&w, &st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let c = client.clone();
        let rt_ref = rt.clone();
        ui.on_close_all_connections(move || {
            let mut st = st_ref.borrow_mut();
            st.latest_connections.clear();
            if st.has_mihomo {
                let cc = c.clone();
                rt_ref.spawn(async move {
                    let _ = cc.close_all_connections().await;
                });
            }
            if let Some(w) = ui_weak.upgrade() {
                w.set_active_conn_count(0);
                refresh_connections(&w, &st);
            }
        });
    }

    // 10. Logs Filter & Clear
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_log_filter_changed(move |lv| {
            let mut st = st_ref.borrow_mut();
            st.log_level_filter = lv;
            if let Some(w) = ui_weak.upgrade() {
                refresh_logs(&w, &st);
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_clear_logs(move || {
            let mut st = st_ref.borrow_mut();
            st.logs.clear();
            if let Some(w) = ui_weak.upgrade() {
                refresh_logs(&w, &st);
            }
        });
    }

    // 11. Settings: One-Click Core Download, Open Data Dir, Mixed Port
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let u_tx = ui_tx.clone();
        ui.on_download_core(move || {
            let dest = st_ref.borrow().paths.root.clone();
            if let Some(w) = ui_weak.upgrade() {
                w.set_core_downloading(true);
                w.set_core_status_text(
                    if cfg!(target_os = "macos") {
                        "正在从 GitHub 下载最新 Mihomo macOS 内核..."
                    } else {
                        "正在从 GitHub 下载最新 Mihomo Windows 内核..."
                    }
                    .into(),
                );
            }
            let tx = u_tx.clone();
            rt_ref.spawn(async move {
                let res = download_latest_mihomo(&dest)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx.send(UiEvent::CoreDownloaded(res));
            });
        });
    }
    {
        let st_ref = state.clone();
        ui.on_open_data_dir(move || {
            let dir = st_ref.borrow().paths.root.clone();
            #[cfg(windows)]
            {
                let _ = std::process::Command::new("explorer.exe").arg(&dir).spawn();
            }
            #[cfg(target_os = "macos")]
            {
                let _ = std::process::Command::new("open").arg(&dir).spawn();
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let plat = platform.clone();
        let c = client.clone();
        let rt_ref = rt.clone();
        ui.on_apply_mixed_port(move |port_str| {
            let Ok(port) = port_str.trim().parse::<u16>() else { return };
            if port < 1024 {
                return;
            }
            let mut st = st_ref.borrow_mut();
            st.settings.mixed_port = port;
            let _ = st.paths.save_settings(&st.settings);
            if st.has_mihomo {
                let cc = c.clone();
                rt_ref.spawn(async move {
                    let _ = cc.patch_mixed_port(port).await;
                });
            }
            if st.connected && st.settings.system_proxy {
                let _ = plat.set_system_proxy(true, "127.0.0.1", port);
            }
            st.push_log("INFO", format!("混合代理端口已修改为 127.0.0.1:{port}"));
            if let Some(w) = ui_weak.upgrade() {
                w.set_mixed_port(port as i32);
                refresh_logs(&w, &st);
            }
        });
    }

    // 12. Theme (Auto System / Light / Dark), Exit IP & AI Unlock, Clipboard, Accent Preset
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let plat = platform.clone();
        ui.on_theme_mode_changed(move |idx| {
            let mut st = st_ref.borrow_mut();
            let mode = ThemeMode::from_index(idx);
            st.settings.theme_mode = mode;
            st.settings.dark_mode = st.settings.resolve_dark(plat.is_system_dark_mode());
            let _ = st.paths.save_settings(&st.settings);
            if let Some(w) = ui_weak.upgrade() {
                w.set_theme_mode(mode.to_index());
                w.set_dark_mode(st.settings.dark_mode);
                let node_name = w.get_active_node_name().to_string();
                w.set_map_image(canvas::render_dot_world_map(
                    st.phase,
                    &node_name,
                    &st.prev_node_name,
                    st.map_transition,
                    st.connected,
                    st.prev_connected,
                    st.settings.dark_mode,
                    st.settings.gradient_preset,
                ));
                w.set_spinner_image(canvas::render_spinner(st.phase, st.settings.dark_mode, false));
                w.set_chart_image(canvas::render_throughput_chart(
                    &st.down_hist,
                    &st.up_hist,
                    st.settings.gradient_preset,
                    st.settings.dark_mode,
                ));
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_theme_toggled(move || {
            let mut st = st_ref.borrow_mut();
            let next_mode = if st.settings.dark_mode {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            };
            st.settings.theme_mode = next_mode;
            st.settings.dark_mode = next_mode == ThemeMode::Dark;
            let _ = st.paths.save_settings(&st.settings);
            if let Some(w) = ui_weak.upgrade() {
                w.set_theme_mode(next_mode.to_index());
                w.set_dark_mode(st.settings.dark_mode);
                let node_name = w.get_active_node_name().to_string();
                w.set_map_image(canvas::render_dot_world_map(
                    st.phase,
                    &node_name,
                    &st.prev_node_name,
                    st.map_transition,
                    st.connected,
                    st.prev_connected,
                    st.settings.dark_mode,
                    st.settings.gradient_preset,
                ));
                w.set_spinner_image(canvas::render_spinner(st.phase, st.settings.dark_mode, false));
                w.set_chart_image(canvas::render_throughput_chart(
                    &st.down_hist,
                    &st.up_hist,
                    st.settings.gradient_preset,
                    st.settings.dark_mode,
                ));
            }
        });
    }
    // In-place fast single-node latency test right on the Dashboard (no page switch!)
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let c = client.clone();
        let proc_ref = mihomo_proc.clone();
        let conn_flag = connected_flag.clone();
        let u_tx = ui_tx.clone();
        ui.on_probe_active_delay(move || {
            let Some(w) = ui_weak.upgrade() else { return };
            let (has_core, connected, target, paths, settings) = {
                let st = st_ref.borrow();
                let tgt = st
                    .resolve_active_real_node()
                    .or_else(|| {
                        let cur = w.get_active_node_name().to_string();
                        if !cur.is_empty() && cur != "未选择节点" && cur != "未导入订阅" {
                            Some(cur)
                        } else {
                            None
                        }
                    });
                (st.has_mihomo, st.connected, tgt, st.paths.clone(), st.settings.clone())
            };
            let Some(target_name) = target else {
                show_toast(&w, "当前未选择可测速节点");
                return;
            };
            w.set_active_delay_testing(true);
            if !has_core {
                w.set_active_delay_testing(false);
                return;
            }
            let cc = c.clone();
            let tx = u_tx.clone();
            let p_ref = proc_ref.clone();
            let c_flag = conn_flag.clone();
            rt_ref.spawn(async move {
                let mut started_temp = false;
                if !connected && !c_flag.load(Ordering::SeqCst) {
                    if let Some(bin) = paths.find_mihomo_binary(settings.mihomo_binary_path.as_deref()) {
                        let mut temp_settings = settings.clone();
                        temp_settings.tun_enabled = false;
                        if let Ok(cfg) = build_runtime_config(&paths, &temp_settings) {
                            let mut guard = p_ref.lock().await;
                            if !guard.is_running() && guard.start(&bin, &paths.root, &cfg).is_ok() {
                                started_temp = true;
                            }
                            drop(guard);
                            let _ = cc.wait_until_ready(3500).await;
                        }
                    }
                }
                let res = cc.test_delay(&target_name, &settings.speedtest_url).await.ok();
                if started_temp && !c_flag.load(Ordering::SeqCst) {
                    p_ref.lock().await.stop();
                }
                let _ = tx.send(UiEvent::LiveDelayProbeDone(target_name, res));
            });
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_sync_active_profile(move || {
            let active_id = {
                let st = st_ref.borrow();
                st.settings
                    .active_profile_id
                    .clone()
                    .and_then(|id| st.settings.profiles.iter().find(|p| p.id == id && p.url.is_some()).map(|p| p.id.clone()))
            };
            if let Some(w) = ui_weak.upgrade() {
                if let Some(id) = active_id {
                    w.invoke_update_profile(id.into());
                } else {
                    show_toast(&w, "当前配置为本地文件或示例配置，已刷新节点列表");
                    w.invoke_run_speedtest();
                }
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rt_ref = rt.clone();
        let u_tx = ui_tx.clone();
        ui.on_run_network_check(move || {
            let (proxy_port, active_node) = {
                let st = st_ref.borrow();
                if st.has_mihomo && st.connected {
                    (Some(st.settings.mixed_port), st.resolve_active_real_node())
                } else {
                    (None, None)
                }
            };
            if let Some(w) = ui_weak.upgrade() {
                w.set_net_checking(true);
            }
            let tx = u_tx.clone();
            rt_ref.spawn(async move {
                let report = inspect_network(proxy_port, active_node).await;
                let _ = tx.send(UiEvent::NetworkChecked(report));
            });
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_copy_text(move |txt| {
            let s = txt.to_string();
            copy_text_to_clipboard(&s);
            if let Some(w) = ui_weak.upgrade() {
                show_toast(&w, format!("已复制到剪贴板：{s}"));
            }
        });
    }
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_grad_changed(move |preset| {
            let mut st = st_ref.borrow_mut();
            st.settings.gradient_preset = preset;
            let _ = st.paths.save_settings(&st.settings);
            if let Some(w) = ui_weak.upgrade() {
                w.set_grad_preset(preset);
                let node_name = w.get_active_node_name().to_string();
                w.set_map_image(canvas::render_dot_world_map(
                    st.phase,
                    &node_name,
                    &st.prev_node_name,
                    st.map_transition,
                    st.connected,
                    st.prev_connected,
                    st.settings.dark_mode,
                    preset,
                ));
                w.set_chart_image(canvas::render_throughput_chart(
                    &st.down_hist,
                    &st.up_hist,
                    preset,
                    st.settings.dark_mode,
                ));
            }
        });
    }

    // 13. Cross-Platform Min/Max Window Bounds + Win11 DWM Rounded Corners + Zero-Stutter Drag & Resize + Hide-to-Tray
    {
        let ui_weak = ui.as_weak();
        Timer::single_shot(Duration::from_millis(50), move || {
            if let Some(w) = ui_weak.upgrade() {
                w.window().with_winit_window(|winit_win| {
                    // Enforce real OS-level min/max window bounds on both Windows and macOS
                    winit_win.set_min_inner_size(Some(
                        i_slint_backend_winit::winit::dpi::LogicalSize::new(900.0_f64, 600.0_f64),
                    ));
                    winit_win.set_max_inner_size(Some(
                        i_slint_backend_winit::winit::dpi::LogicalSize::new(1320.0_f64, 840.0_f64),
                    ));
                    #[cfg(windows)]
                    {
                        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                        if let Ok(handle) = winit_win.window_handle() {
                            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                                let hwnd =
                                    win32.hwnd.get() as windows_sys::Win32::Foundation::HWND;
                                const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
                                const DWMWCP_ROUND: u32 = 2;
                                unsafe {
                                    windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                                        hwnd,
                                        DWMWA_WINDOW_CORNER_PREFERENCE,
                                        &DWMWCP_ROUND as *const u32 as *const std::ffi::c_void,
                                        std::mem::size_of::<u32>() as u32,
                                    );
                                }
                            }
                        }
                    }
                });
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_window_start_drag(move || {
            let weak = ui_weak.clone();
            Timer::single_shot(Duration::from_millis(0), move || {
                let Some(w) = weak.upgrade() else { return };
                let _ = w.window().dispatch_event_with_result(
                    slint::platform::WindowEvent::PointerReleased {
                        position: slint::LogicalPosition::new(-1.0, -1.0),
                        button: slint::platform::PointerEventButton::Left,
                    },
                );
                let _ = w
                    .window()
                    .dispatch_event_with_result(slint::platform::WindowEvent::PointerExited);

                w.window().with_winit_window(|winit_win| {
                    #[cfg(windows)]
                    {
                        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                        if let Ok(handle) = winit_win.window_handle() {
                            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                                let hwnd =
                                    win32.hwnd.get() as windows_sys::Win32::Foundation::HWND;
                                const WM_SYSCOMMAND: u32 = 0x0112;
                                const SC_MOVE_CAPTION: usize = 0xF012;
                                unsafe {
                                    let mut pt =
                                        windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
                                    windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(
                                        &mut pt,
                                    );
                                    let lparam =
                                        ((pt.y as u16 as isize) << 16) | (pt.x as u16 as isize);
                                    windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture(
                                    );
                                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                                        hwnd,
                                        WM_SYSCOMMAND,
                                        SC_MOVE_CAPTION,
                                        lparam,
                                    );
                                }
                                return;
                            }
                        }
                    }
                    let _ = winit_win.drag_window();
                });
            });
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_window_start_resize(move |edge| {
            let weak = ui_weak.clone();
            Timer::single_shot(Duration::from_millis(0), move || {
                let Some(w) = weak.upgrade() else { return };
                let _ = w.window().dispatch_event_with_result(
                    slint::platform::WindowEvent::PointerReleased {
                        position: slint::LogicalPosition::new(-1.0, -1.0),
                        button: slint::platform::PointerEventButton::Left,
                    },
                );
                let _ = w
                    .window()
                    .dispatch_event_with_result(slint::platform::WindowEvent::PointerExited);

                w.window().with_winit_window(|winit_win| {
                    #[cfg(windows)]
                    {
                        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                        if let Ok(handle) = winit_win.window_handle() {
                            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                                let hwnd =
                                    win32.hwnd.get() as windows_sys::Win32::Foundation::HWND;
                                const WM_SYSCOMMAND: u32 = 0x0112;
                                let sc_size: usize = 0xF000 | ((edge as usize) & 0x0F);
                                unsafe {
                                    let mut pt =
                                        windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
                                    windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(
                                        &mut pt,
                                    );
                                    let lparam =
                                        ((pt.y as u16 as isize) << 16) | (pt.x as u16 as isize);
                                    windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture(
                                    );
                                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                                        hwnd,
                                        WM_SYSCOMMAND,
                                        sc_size,
                                        lparam,
                                    );
                                }
                            }
                        }
                    }
                    #[cfg(not(windows))]
                    {
                        use i_slint_backend_winit::winit::window::ResizeDirection;
                        let dir = match edge {
                            1 => Some(ResizeDirection::West),
                            2 => Some(ResizeDirection::East),
                            3 => Some(ResizeDirection::North),
                            4 => Some(ResizeDirection::NorthWest),
                            5 => Some(ResizeDirection::NorthEast),
                            6 => Some(ResizeDirection::South),
                            7 => Some(ResizeDirection::SouthWest),
                            8 => Some(ResizeDirection::SouthEast),
                            _ => None,
                        };
                        if let Some(d) = dir {
                            let _ = winit_win.drag_resize_window(d);
                        }
                    }
                });
            });
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_window_minimize(move || {
            if let Some(w) = ui_weak.upgrade() {
                w.window().set_minimized(true);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_window_toggle_maximize(move || {
            if let Some(w) = ui_weak.upgrade() {
                let next = !w.window().is_maximized();
                w.window().set_maximized(next);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let has_tray = tray_handle.is_some();
        let vis = window_visible.clone();
        ui.on_window_close(move || {
            if let Some(w) = ui_weak.upgrade() {
                if has_tray {
                    // Hide to system tray without stopping proxy — pause UI animations & background polling!
                    vis.set(false);
                    let _ = w.hide();
                } else {
                    let _ = slint::quit_event_loop();
                }
            }
        });
    }

    // Apply native Windows Taskbar Icon + Win11 Rounded Corners on window creation
    {
        let ui_weak = ui.as_weak();
        Timer::single_shot(Duration::from_millis(80), move || {
            if let Some(w) = ui_weak.upgrade() {
                w.window().with_winit_window(|winit_win| {
                    if let Ok(icon) = i_slint_backend_winit::winit::window::Icon::from_rgba(
                        tray::render_app_icon_rgba(64),
                        64,
                        64,
                    ) {
                        winit_win.set_window_icon(Some(icon));
                    }
                });
            }
        });
    }

    // ---- 60ms Async UI Event & System Tray Pump ----
    let pump_timer = Timer::default();
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let rx_ref = ui_rx.clone();
        let rt_ref = rt.clone();
        let c = client.clone();
        let plat = platform.clone();
        let proc_ref = mihomo_proc.clone();
        let t_tx = traffic_tx.clone();
        let l_tx = log_tx.clone();
        let u_tx = ui_tx.clone();
        let sh_pump = stream_handles.clone();
        let vis_pump = window_visible.clone();
        let si_pump = single_instance.clone();

        pump_timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            let Some(w) = ui_weak.upgrade() else { return };

            // 1. Drain async UI events
            while let Ok(ev) = rx_ref.borrow_mut().try_recv() {
                match ev {
                    UiEvent::ProxiesLoaded(mut snap) => {
                        let mut st = st_ref.borrow_mut();
                        if !snap.groups.is_empty() {
                            // Preserve previously measured latency if Mihomo's fresh snapshot has None
                            for (name, node) in snap.nodes.iter_mut() {
                                if node.delay_ms.is_none() {
                                    if let Some(old) = st.nodes_map.get(name) {
                                        node.delay_ms = old.delay_ms;
                                    }
                                }
                            }
                            st.real_groups = snap.groups;
                            st.nodes_map = snap.nodes;
                            if st.active_group_idx >= st.real_groups.len() {
                                st.active_group_idx = 0;
                            }
                            refresh_group_pills(&w, &st);
                            refresh_node_list(&w, &mut st);
                            // If connected and active node has no latency yet, probe immediately!
                            if st.connected {
                                if let Some(target) = st.resolve_active_real_node() {
                                    let needs_probe = st
                                        .nodes_map
                                        .get(&target)
                                        .and_then(|n| n.delay_ms)
                                        .is_none();
                                    if needs_probe {
                                        let cc = c.clone();
                                        let url = st.settings.speedtest_url.clone();
                                        let tx = u_tx.clone();
                                        rt_ref.spawn(async move {
                                            if let Ok(ms) = cc.test_delay(&target, &url).await {
                                                let _ = tx.send(UiEvent::LiveDelayUpdated(target, ms));
                                            }
                                        });
                                    }
                                }
                            }
                        }
                    }
                    UiEvent::SpeedtestFinished(results) => {
                        let mut st = st_ref.borrow_mut();
                        let ok_count = results.iter().filter(|(_, d)| d.is_some()).count();
                        for (name, delay) in results {
                            if let Some(n) = st.nodes_map.get_mut(&name) {
                                n.delay_ms = delay;
                            }
                            if let Some(n) = st.demo_nodes.iter_mut().find(|n| n.name == name) {
                                n.delay_ms = delay;
                            }
                        }
                        w.set_ping_testing(false);
                        refresh_node_list(&w, &mut st);
                        show_toast(&w, format!("测速完成 · {ok_count} 个节点连通"));
                    }
                    UiEvent::ProfileImported(res) => {
                        w.set_profile_busy(false);
                        match res {
                            Ok(meta) => {
                                let mut st = st_ref.borrow_mut();
                                st.settings.active_profile_id = Some(meta.id.clone());
                                st.settings.profiles.push(meta.clone());
                                let _ = st.paths.save_settings(&st.settings);
                                st.push_log(
                                    "INFO",
                                    format!("订阅导入成功: {} ({} 节点)", meta.name, meta.node_count),
                                );
                                if st.has_mihomo && st.connected {
                                    spawn_reload_and_fetch_proxies(
                                        &rt_ref,
                                        c.clone(),
                                        st.paths.clone(),
                                        st.settings.clone(),
                                        u_tx.clone(),
                                    );
                                }
                                sync_local_profile_nodes(&w, &mut st);
                                refresh_profiles(&w, &st);
                                refresh_logs(&w, &st);
                                show_toast(
                                    &w,
                                    format!("导入成功：{}（{} 个节点）", meta.name, meta.node_count),
                                );
                            }
                            Err(err) => {
                                show_toast(&w, format!("导入失败：{err}"));
                            }
                        }
                    }
                    UiEvent::ProfileUpdated(res) => {
                        w.set_profile_busy(false);
                        match res {
                            Ok(meta) => {
                                let mut st = st_ref.borrow_mut();
                                if let Some(existing) =
                                    st.settings.profiles.iter_mut().find(|p| p.id == meta.id)
                                {
                                    *existing = meta.clone();
                                }
                                let _ = st.paths.save_settings(&st.settings);
                                if st.has_mihomo
                                    && st.settings.active_profile_id.as_deref()
                                        == Some(meta.id.as_str())
                                {
                                    spawn_reload_and_fetch_proxies(
                                        &rt_ref,
                                        c.clone(),
                                        st.paths.clone(),
                                        st.settings.clone(),
                                        u_tx.clone(),
                                    );
                                }
                                refresh_profiles(&w, &st);
                                show_toast(
                                    &w,
                                    format!("已更新：{}（{} 个节点）", meta.name, meta.node_count),
                                );
                            }
                            Err(err) => {
                                show_toast(&w, format!("更新失败：{err}"));
                            }
                        }
                    }
                    UiEvent::NetworkChecked(report) => {
                        w.set_net_checking(false);
                        w.set_net_via_proxy(report.via_proxy);
                        w.set_net_active_node(
                            report.active_node.unwrap_or_default().into(),
                        );
                        w.set_net_exit_ip(report.exit_ip.into());
                        w.set_net_location(report.location.into());
                        w.set_net_isp(report.isp.into());
                        w.set_net_checked_at(report.checked_at.into());
                        let rows: Vec<UiServiceProbe> = report
                            .services
                            .into_iter()
                            .map(|s| UiServiceProbe {
                                name: s.name.into(),
                                status_code: s.status.as_code(),
                                detail: s.detail.into(),
                                delay_text: s
                                    .delay_ms
                                    .map(|ms| format!("{ms} ms"))
                                    .unwrap_or_default()
                                    .into(),
                            })
                            .collect();
                        w.set_net_services(ModelRc::new(VecModel::from(rows)));
                    }
                    UiEvent::AppsScanned(list) => {
                        w.set_apps_scanning(false);
                        let mut st = st_ref.borrow_mut();
                        st.scanned_apps = list;
                        refresh_scanned_apps(&w, &st);
                    }
                    UiEvent::LiveDelayUpdated(node, delay) => {
                        let mut st = st_ref.borrow_mut();
                        if let Some(n) = st.nodes_map.get_mut(&node) {
                            n.delay_ms = Some(delay);
                        }
                        if st.resolve_active_real_node().as_deref() == Some(node.as_str())
                            || w.get_active_node_name().as_str() == node.as_str()
                        {
                            w.set_active_node_ping(format!("{delay} ms").into());
                        }
                        refresh_node_list(&w, &mut st);
                    }
                    UiEvent::LiveDelayProbeDone(node, delay_opt) => {
                        w.set_active_delay_testing(false);
                        let mut st = st_ref.borrow_mut();
                        if let Some(ms) = delay_opt {
                            if let Some(n) = st.nodes_map.get_mut(&node) {
                                n.delay_ms = Some(ms);
                            }
                            w.set_active_node_ping(format!("{ms} ms").into());
                            refresh_node_list(&w, &mut st);
                            show_toast(&w, format!("{node} 实测延迟 {ms} ms"));
                        } else {
                            show_toast(&w, format!("{node} 测速超时，请重试"));
                        }
                    }
                    UiEvent::CoreDownloaded(res) => {
                        w.set_core_downloading(false);
                        match res {
                            Ok((bin_path, tag)) => {
                                let mut st = st_ref.borrow_mut();
                                st.has_mihomo = true;
                                st.settings.mihomo_binary_path =
                                    Some(bin_path.to_string_lossy().to_string());
                                let _ = st.paths.save_settings(&st.settings);
                                st.push_log(
                                    "INFO",
                                    format!("Mihomo {tag} 下载完成: {}", bin_path.display()),
                                );
                                w.set_core_status_text(
                                    format!("Mihomo {tag} 运行中 · {}", st.settings.controller_addr)
                                        .into(),
                                );
                                if let Ok(cfg) = build_runtime_config(&st.paths, &st.settings) {
                                    let workdir = st.paths.root.clone();
                                    let p = proc_ref.clone();
                                    let cc = c.clone();
                                    let ttx = t_tx.clone();
                                    let ltx = l_tx.clone();
                                    let sh = sh_pump.clone();
                                    let utx = u_tx.clone();
                                    let port = st.settings.mixed_port;
                                    let sys_proxy = st.settings.system_proxy;
                                    let pl = plat.clone();
                                    rt_ref.spawn(async move {
                                        if p.lock().await.start(&bin_path, &workdir, &cfg).is_ok() {
                                            if sys_proxy {
                                                let _ =
                                                    pl.set_system_proxy(true, "127.0.0.1", port);
                                            }
                                            tokio::time::sleep(Duration::from_millis(900)).await;
                                            restart_streams(&sh, &cc, ttx, ltx);
                                            if let Ok(snap) = cc.get_proxies_snapshot().await {
                                                let _ = utx.send(UiEvent::ProxiesLoaded(snap));
                                            }
                                        }
                                    });
                                }
                                refresh_logs(&w, &st);
                            }
                            Err(err) => {
                                w.set_core_status_text(format!("下载失败：{err}").into());
                            }
                        }
                    }
                    UiEvent::ConnectionsUpdated(snap) => {
                        let mut st = st_ref.borrow_mut();
                        st.latest_connections = snap.items;
                        w.set_total_down(format_bytes(snap.download_total).into());
                        w.set_total_up(format_bytes(snap.upload_total).into());
                        w.set_active_conn_count(snap.active_count as i32);
                        refresh_connections(&w, &st);
                    }
                    UiEvent::Log(lv, msg) => {
                        let mut st = st_ref.borrow_mut();
                        st.push_log(&lv, msg);
                        refresh_logs(&w, &st);
                    }
                }
            }

            let restore_and_focus = |w: &MainWindow| {
                vis_pump.set(true);
                let _ = w.show();
                w.window().set_minimized(false);
                {
                    let st = st_ref.borrow();
                    w.set_wave_image(canvas::render_traffic_wave(
                        &st.down_hist,
                        &st.up_hist,
                        st.settings.gradient_preset,
                        st.connected,
                    ));
                    if w.get_active_tab() == 3 {
                        w.set_chart_image(canvas::render_throughput_chart(
                            &st.down_hist,
                            &st.up_hist,
                            st.settings.gradient_preset,
                            st.settings.dark_mode,
                        ));
                    }
                    refresh_logs(w, &st);
                }
                w.window().with_winit_window(|winit_win| {
                    winit_win.set_visible(true);
                    winit_win.set_minimized(false);
                    winit_win.focus_window();
                    #[cfg(windows)]
                    {
                        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                        use windows_sys::Win32::UI::WindowsAndMessaging::{
                            SW_RESTORE, SetForegroundWindow, ShowWindow,
                        };
                        if let Ok(h) = winit_win.window_handle() {
                            if let RawWindowHandle::Win32(win32) = h.as_raw() {
                                let hwnd = win32.hwnd.get() as *mut core::ffi::c_void;
                                unsafe {
                                    ShowWindow(hwnd, SW_RESTORE);
                                    SetForegroundWindow(hwnd);
                                }
                            }
                        }
                    }
                });
            };

            // 1.5. Wake & focus window if user launched a second XChain.exe instance!
            if si_pump
                .borrow()
                .as_ref()
                .is_some_and(|g| g.poll_show_request())
            {
                restore_and_focus(&w);
            }

            // 2. Poll Windows System Tray events & keep connect label / mode checkmarks / TUN synced
            if let Some(ref th) = tray_handle {
                let (cur_connected, cur_mode, cur_tun) = {
                    let st = st_ref.borrow();
                    (st.connected, st.settings.routing_mode, st.settings.tun_enabled)
                };
                if *last_tray_sync.borrow() != (cur_connected, cur_mode, cur_tun) {
                    th.sync_state(cur_connected, cur_mode, cur_tun);
                    *last_tray_sync.borrow_mut() = (cur_connected, cur_mode, cur_tun);
                }

                while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                    if matches!(
                        ev,
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } | TrayIconEvent::DoubleClick {
                            button: MouseButton::Left,
                            ..
                        }
                    ) {
                        restore_and_focus(&w);
                    }
                }
                while let Ok(ev) = MenuEvent::receiver().try_recv() {
                    if ev.id == th.show_id {
                        restore_and_focus(&w);
                    } else if ev.id == th.toggle_connect_id {
                        w.invoke_toggle_power();
                        let (c, m, t) = {
                            let st = st_ref.borrow();
                            (st.connected, st.settings.routing_mode, st.settings.tun_enabled)
                        };
                        th.sync_state(c, m, t);
                        *last_tray_sync.borrow_mut() = (c, m, t);
                    } else if ev.id == th.mode_rule_id {
                        if w.get_routing_mode() != 0 {
                            w.set_routing_mode(0);
                            w.invoke_mode_changed(0);
                        }
                        // Re-assert radio checkmarks immediately so re-clicking active mode never unchecks it
                        let (c, m, t) = {
                            let st = st_ref.borrow();
                            (st.connected, st.settings.routing_mode, st.settings.tun_enabled)
                        };
                        th.sync_state(c, m, t);
                        *last_tray_sync.borrow_mut() = (c, m, t);
                    } else if ev.id == th.mode_global_id {
                        if w.get_routing_mode() != 1 {
                            w.set_routing_mode(1);
                            w.invoke_mode_changed(1);
                        }
                        let (c, m, t) = {
                            let st = st_ref.borrow();
                            (st.connected, st.settings.routing_mode, st.settings.tun_enabled)
                        };
                        th.sync_state(c, m, t);
                        *last_tray_sync.borrow_mut() = (c, m, t);
                    } else if ev.id == th.tun_id {
                        let next = !w.get_tun_enabled();
                        w.set_tun_enabled(next);
                        w.invoke_tun_toggled(next);
                        let (c, m, t) = {
                            let st = st_ref.borrow();
                            (st.connected, st.settings.routing_mode, st.settings.tun_enabled)
                        };
                        th.sync_state(c, m, t);
                        *last_tray_sync.borrow_mut() = (c, m, t);
                    } else if ev.id == th.quit_id {
                        // Clean shutdown: stop WS streams + disable system proxy + stop Mihomo + exit
                        stop_streams(&sh_pump);
                        let port = st_ref.borrow().settings.mixed_port;
                        let _ = plat.set_system_proxy(false, "127.0.0.1", port);
                        rt_ref.block_on(async {
                            proc_ref.lock().await.stop();
                        });
                        let _ = slint::quit_event_loop();
                    }
                }
            }
        });
    }

    // ---- Smooth 25fps Map Zoom-In / Radar Pulse + Loading Spinner Timer (0% CPU when hidden/idle!) ----
    let anim_timer = Timer::default();
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let vis_anim = window_visible.clone();
        let map_disconnected_drawn = Rc::new(Cell::new(false));
        let frame_counter = Rc::new(Cell::new(0u32));
        anim_timer.start(TimerMode::Repeated, Duration::from_millis(40), move || {
            let Some(w) = ui_weak.upgrade() else { return };
            if !is_window_active(&w, &vis_anim) {
                return;
            }
            let fc = frame_counter.get().wrapping_add(1);
            frame_counter.set(fc);
            let mut st = st_ref.borrow_mut();

            let is_busy = w.get_profile_busy()
                || w.get_ping_testing()
                || w.get_core_downloading()
                || w.get_active_delay_testing()
                || w.get_apps_scanning();
            let is_zooming = st.map_transition < 1.0;

            if is_busy || is_zooming || st.connected {
                st.phase = (st.phase + 0.08) % (std::f32::consts::TAU * 100.0);
            }

            if is_busy {
                w.set_spinner_image(canvas::render_spinner(st.phase, st.settings.dark_mode, false));
                w.set_spinner_white_image(canvas::render_spinner(st.phase, st.settings.dark_mode, true));
            }

            let node_name = w.get_active_node_name().to_string();
            if is_zooming {
                st.map_transition = (st.map_transition + 0.085).min(1.0);
                w.set_map_image(canvas::render_dot_world_map(
                    st.phase,
                    &node_name,
                    &st.prev_node_name,
                    st.map_transition,
                    st.connected,
                    st.prev_connected,
                    st.settings.dark_mode,
                    st.settings.gradient_preset,
                ));
                if st.map_transition >= 1.0 {
                    st.prev_connected = st.connected;
                    st.prev_node_name = node_name;
                }
                map_disconnected_drawn.set(!st.connected && st.map_transition >= 1.0);
                return;
            }

            if !st.connected {
                if !map_disconnected_drawn.get() {
                    w.set_map_image(canvas::render_dot_world_map(
                        0.0,
                        &node_name,
                        &st.prev_node_name,
                        1.0,
                        false,
                        false,
                        st.settings.dark_mode,
                        st.settings.gradient_preset,
                    ));
                    map_disconnected_drawn.set(true);
                }
                return;
            }

            map_disconnected_drawn.set(false);
            // Smooth ~12.5fps fluid comet-tail glide on Dashboard (reuses cached static base Pixmap -> <0.4ms CPU, 0MB RAM growth!)
            if w.get_active_tab() == 0 && fc % 2 == 0 {
                w.set_map_image(canvas::render_dot_world_map(
                    st.phase,
                    &node_name,
                    &st.prev_node_name,
                    1.0,
                    true,
                    true,
                    st.settings.dark_mode,
                    st.settings.gradient_preset,
                ));
            }
        });
    }

    // ---- 1Hz Telemetry Timer (Zero background HTTP/probe storms when hidden in tray + in-flight guards!) ----
    let telemetry_timer = Timer::default();
    {
        let st_ref = state.clone();
        let ui_weak = ui.as_weak();
        let t_rx = traffic_rx.clone();
        let l_rx = log_rx.clone();
        let c_poll = client.clone();
        let rt_ref = rt.clone();
        let u_tx = ui_tx.clone();
        let plat_poll = platform.clone();
        let vis_tel = window_visible.clone();
        let tick_counter = Rc::new(RefCell::new(0u64));
        let conns_in_flight = Arc::new(AtomicBool::new(false));
        let delay_in_flight = Arc::new(AtomicBool::new(false));

        telemetry_timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            let Some(w) = ui_weak.upgrade() else { return };
            let mut st = st_ref.borrow_mut();
            let tick = {
                let mut tc = tick_counter.borrow_mut();
                *tc = tc.wrapping_add(1);
                *tc
            };
            let visible = is_window_active(&w, &vis_tel);

            // Always drain live traffic & log channels in O(1) so memory never grows, even while hidden
            let mut latest_tick: Option<TrafficTick> = None;
            while let Ok(t) = t_rx.borrow_mut().try_recv() {
                latest_tick = Some(t);
            }
            let (down_bps, up_bps) = if let Some(t) = latest_tick {
                (t.down_bytes, t.up_bytes)
            } else if st.connected && !st.has_mihomo {
                let s = (st.phase * 1.7).sin().abs();
                let down = ((18.0 + s * 30.0) * 1024.0 * 1024.0) as u64;
                let up = ((1.2 + s * 2.4) * 1024.0 * 1024.0) as u64;
                (down, up)
            } else {
                (0, 0)
            };
            st.down_hist.push(down_bps as f32 / (1024.0 * 1024.0));
            if st.down_hist.len() > 20 {
                st.down_hist.remove(0);
            }
            st.up_hist.push(up_bps as f32 / (1024.0 * 1024.0));
            if st.up_hist.len() > 20 {
                st.up_hist.remove(0);
            }

            // Accumulate persistent per-profile traffic statistics (works for BOTH airport & self-hosted VPS profiles!)
            if st.connected && (down_bps > 0 || up_bps > 0) {
                let target_idx = st
                    .settings
                    .active_profile_id
                    .as_deref()
                    .and_then(|aid| st.settings.profiles.iter().position(|p| p.id == aid))
                    .or_else(|| if st.settings.profiles.is_empty() { None } else { Some(0) });
                if let Some(idx) = target_idx {
                    let prof = &mut st.settings.profiles[idx];
                    prof.local_down_bytes = prof.local_down_bytes.saturating_add(down_bps);
                    prof.local_up_bytes = prof.local_up_bytes.saturating_add(up_bps);
                }
                if tick % 15 == 0 {
                    let _ = st.paths.save_settings(&st.settings);
                }
                if visible {
                    refresh_profiles(&w, &st);
                }
            }

            let mut log_dirty = false;
            while let Ok(entry) = l_rx.borrow_mut().try_recv() {
                st.logs.push(entry);
                if st.logs.len() > 250 {
                    st.logs.remove(0);
                }
                log_dirty = true;
            }

            // While hidden in system tray or minimized: ZERO UI rasterization, ZERO REST polling, ZERO outbound delay probes!
            if !visible {
                return;
            }

            // Auto-sync Windows dark/light theme every 2s when ThemeMode::System is active
            if tick % 2 == 0 && st.settings.theme_mode == ThemeMode::System {
                let sys_dark = plat_poll.is_system_dark_mode();
                if st.settings.dark_mode != sys_dark {
                    st.settings.dark_mode = sys_dark;
                    w.set_dark_mode(sys_dark);
                    w.set_chart_image(canvas::render_throughput_chart(
                        &st.down_hist,
                        &st.up_hist,
                        st.settings.gradient_preset,
                        sys_dark,
                    ));
                }
            }

            // Live active-node real delay probe every 5s (only while window is visible + in-flight guarded!)
            if tick % 5 == 0
                && st.has_mihomo
                && st.connected
                && !delay_in_flight.swap(true, Ordering::AcqRel)
            {
                if let Some(target) = st.resolve_active_real_node() {
                    let cc = c_poll.clone();
                    let url = st.settings.speedtest_url.clone();
                    let tx = u_tx.clone();
                    let flag = delay_in_flight.clone();
                    rt_ref.spawn(async move {
                        if let Ok(ms) = cc.test_delay(&target, &url).await {
                            let _ = tx.send(UiEvent::LiveDelayUpdated(target, ms));
                        }
                        flag.store(false, Ordering::Release);
                    });
                } else {
                    delay_in_flight.store(false, Ordering::Release);
                }
            }

            w.set_speed_down(format_speed(down_bps).into());
            w.set_speed_up(format_speed(up_bps).into());
            if down_bps > 0 || up_bps > 0 || tick <= 2 || (st.connected && tick % 3 == 0) {
                w.set_wave_image(canvas::render_traffic_wave(
                    &st.down_hist,
                    &st.up_hist,
                    st.settings.gradient_preset,
                    st.connected,
                ));
            }

            let uptime = format_uptime(st.started_at.elapsed());
            w.set_uptime_text(if st.connected { uptime.clone().into() } else { "00:00:00".into() });
            let prefix = if !st.connected {
                if st.settings.profiles.is_empty() && st.has_mihomo {
                    "未连接 · 请先导入订阅".to_string()
                } else {
                    "未连接 · 点击按钮启动".to_string()
                }
            } else {
                format!("已连接 · {uptime}")
            };
            w.set_status_line(prefix.into());

            // Poll Mihomo connections every 2s (only while visible + in-flight guarded!)
            if tick % 2 == 0
                && st.has_mihomo
                && st.connected
                && !conns_in_flight.swap(true, Ordering::AcqRel)
            {
                let cc = c_poll.clone();
                let tx = u_tx.clone();
                let flag = conns_in_flight.clone();
                rt_ref.spawn(async move {
                    if let Ok(snap) = cc.get_connections().await {
                        let _ = tx.send(UiEvent::ConnectionsUpdated(snap));
                    }
                    flag.store(false, Ordering::Release);
                });
            }

            if w.get_active_tab() == 3 {
                w.set_chart_image(canvas::render_throughput_chart(
                    &st.down_hist,
                    &st.up_hist,
                    st.settings.gradient_preset,
                    st.settings.dark_mode,
                ));
                if !st.has_mihomo {
                    if st.latest_connections.is_empty() {
                        st.latest_connections = vec![
                            ConnectionItem {
                                id: "demo_c1".into(),
                                host: "api.github.com:443".into(),
                                chain: "香港 IEPL 01".into(),
                                total_bytes: 1_240_000,
                            },
                            ConnectionItem {
                                id: "demo_c2".into(),
                                host: "generativelanguage.googleapis.com:443".into(),
                                chain: "硅谷 AI 专线".into(),
                                total_bytes: 4_820_000,
                            },
                            ConnectionItem {
                                id: "demo_c3".into(),
                                host: "cdn.jsdelivr.net:443".into(),
                                chain: "DIRECT".into(),
                                total_bytes: 620_000,
                            },
                        ];
                    }
                    w.set_total_down("1.84 GB".into());
                    w.set_total_up("142.6 MB".into());
                    w.set_active_conn_count(st.latest_connections.len() as i32);
                    refresh_connections(&w, &st);
                }
            }

            if log_dirty {
                refresh_logs(&w, &st);
            }
        });
    }

    // Show main window and keep event loop alive even when hidden to system tray
    ui.show()?;
    let _ = slint::run_event_loop_until_quit();

    // Cleanup on true exit: stop WS streams + disable system proxy + terminate Mihomo child
    stop_streams(&stream_handles);
    let port = state.borrow().settings.mixed_port;
    let _ = platform.set_system_proxy(false, "127.0.0.1", port);
    rt.block_on(async {
        mihomo_proc.lock().await.stop();
    });

    Ok(())
}
