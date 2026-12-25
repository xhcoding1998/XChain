use crate::config::RoutingMode;
use anyhow::{Context, Result};
use futures_util::StreamExt;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::connect_async;
use tracing::{info, warn};

#[derive(Debug, Clone)]
pub struct ProxyNode {
    pub name: String,
    pub proto: String,
    pub delay_ms: Option<u32>,
    pub group: String,
}

#[derive(Debug, Clone)]
pub struct ProxyGroup {
    pub name: String,
    pub kind: String,
    pub now: String,
    pub all: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ProxiesSnapshot {
    pub groups: Vec<ProxyGroup>,
    pub nodes: HashMap<String, ProxyNode>,
}

#[derive(Debug, Clone)]
pub struct TrafficTick {
    pub up_bytes: u64,
    pub down_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub time: String,
    pub level: String,
    pub payload: String,
}

#[derive(Debug, Clone)]
pub struct ConnectionItem {
    pub id: String,
    pub host: String,
    pub chain: String,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct ConnectionsSnapshot {
    pub download_total: u64,
    pub upload_total: u64,
    pub active_count: usize,
    pub items: Vec<ConnectionItem>,
}

#[cfg(windows)]
mod job_object {
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// Wraps a Windows Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    /// Whenever `XChain.exe` exits normally, crashes, or is force-killed (e.g. Task Manager /
    /// `taskkill /F`), the Windows kernel closes this handle and immediately terminates the
    /// assigned `mihomo.exe` child process so no zombie processes can ever linger.
    pub struct JobGuard(HANDLE);

    unsafe impl Send for JobGuard {}
    unsafe impl Sync for JobGuard {}

    impl JobGuard {
        pub fn create_and_assign(process_handle: *mut c_void) -> Option<Self> {
            unsafe {
                let job = CreateJobObjectW(ptr::null(), ptr::null());
                if job.is_null() {
                    return None;
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok_set = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok_set == 0 {
                    CloseHandle(job);
                    return None;
                }
                let ok_assign = AssignProcessToJobObject(job, process_handle as HANDLE);
                if ok_assign == 0 {
                    CloseHandle(job);
                    return None;
                }
                Some(Self(job))
            }
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            unsafe {
                if !self.0.is_null() {
                    CloseHandle(self.0);
                    self.0 = ptr::null_mut();
                }
            }
        }
    }
}

pub struct MihomoProcess {
    child: Option<Child>,
    #[cfg(windows)]
    job: Option<job_object::JobGuard>,
}

impl MihomoProcess {
    pub fn new() -> Self {
        Self {
            child: None,
            #[cfg(windows)]
            job: None,
        }
    }

    pub fn is_running(&mut self) -> bool {
        if let Some(child) = self.child.as_mut() {
            matches!(child.try_wait(), Ok(None))
        } else {
            false
        }
    }

    pub fn start(&mut self, binary: &Path, workdir: &Path, config_file: &Path) -> Result<()> {
        self.start_with_logs(binary, workdir, config_file, None)
    }

    pub fn start_with_logs(
        &mut self,
        binary: &Path,
        workdir: &Path,
        config_file: &Path,
        log_tx: Option<mpsc::Sender<LogEntry>>,
    ) -> Result<()> {
        self.stop();
        let mut cmd = Command::new(binary);
        cmd.arg("-d")
            .arg(workdir)
            .arg("-f")
            .arg(config_file)
            .stdout(Stdio::null())
            .stderr(if log_tx.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .kill_on_drop(true);

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn mihomo binary at {}", binary.display()))?;
        info!("Spawned mihomo process (pid={:?})", child.id());

        #[cfg(windows)]
        {
            if let Some(raw_handle) = child.raw_handle() {
                match job_object::JobGuard::create_and_assign(raw_handle) {
                    Some(guard) => {
                        self.job = Some(guard);
                        info!("Bound mihomo process to Windows Job Object (kill-on-close)");
                    }
                    None => {
                        warn!("Failed to bind mihomo process to Windows Job Object");
                    }
                }
            }
        }

        if let (Some(tx), Some(stderr)) = (log_tx, child.stderr.take()) {
            tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, BufReader};
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let level = if trimmed.to_ascii_lowercase().contains("error")
                        || trimmed.to_ascii_lowercase().contains("fatal")
                    {
                        "ERROR"
                    } else if trimmed.to_ascii_lowercase().contains("warn") {
                        "WARN"
                    } else {
                        "INFO"
                    };
                    if tx
                        .send(LogEntry {
                            time: chrono::Local::now().format("%H:%M:%S").to_string(),
                            level: level.into(),
                            payload: trimmed.to_string(),
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }

        self.child = Some(child);
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
        #[cfg(windows)]
        {
            // Dropping the JobGuard closes the Job Object handle and immediately terminates
            // any process still attached to it.
            self.job.take();
        }
    }
}

impl Default for MihomoProcess {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MihomoProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone)]
pub struct MihomoClient {
    base_url: String,
    ws_base: String,
    secret: String,
    http: reqwest::Client,
}

impl MihomoClient {
    pub fn new(controller_addr: &str, secret: &str) -> Self {
        let clean = controller_addr
            .trim()
            .trim_start_matches("http://")
            .trim_start_matches("https://");
        Self {
            base_url: format!("http://{clean}"),
            ws_base: format!("ws://{clean}"),
            secret: secret.to_string(),
            http: reqwest::Client::builder()
                .no_proxy()
                .pool_max_idle_per_host(2)
                .timeout(std::time::Duration::from_secs(6))
                .build()
                .expect("reqwest client"),
        }
    }

    fn auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.secret.is_empty() {
            req
        } else {
            req.bearer_auth(&self.secret)
        }
    }

    pub async fn get_version(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Ver {
            version: String,
        }
        let v: Ver = self
            .auth(self.http.get(format!("{}/version", self.base_url)))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(v.version)
    }

    pub async fn get_proxies(&self) -> Result<(String, String, Vec<ProxyNode>)> {
        #[derive(Deserialize)]
        struct Resp {
            proxies: HashMap<String, ProxyDetail>,
        }
        #[derive(Deserialize)]
        struct ProxyDetail {
            #[serde(rename = "type")]
            kind: String,
            now: Option<String>,
            all: Option<Vec<String>>,
            history: Option<Vec<DelayItem>>,
        }
        #[derive(Deserialize)]
        struct DelayItem {
            delay: u32,
        }

        let resp: Resp = self
            .auth(self.http.get(format!("{}/proxies", self.base_url)))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        // Find primary Selector group (prefer PROXY / 节点选择 / first Selector)
        let selector_name = ["PROXY", "节点选择", "Proxy", "GLOBAL"]
            .iter()
            .find(|k| resp.proxies.get(**k).is_some_and(|p| p.all.is_some()))
            .map(|s| s.to_string())
            .or_else(|| {
                resp.proxies
                    .iter()
                    .find(|(_, p)| p.kind.eq_ignore_ascii_case("Selector") && p.all.is_some())
                    .map(|(k, _)| k.clone())
            })
            .unwrap_or_else(|| "PROXY".to_string());

        let (active_now, candidate_names) = resp
            .proxies
            .get(&selector_name)
            .map(|g| (g.now.clone().unwrap_or_default(), g.all.clone().unwrap_or_default()))
            .unwrap_or_default();

        let mut nodes = Vec::new();
        for name in candidate_names {
            if matches!(name.as_str(), "DIRECT" | "REJECT") {
                continue;
            }
            if let Some(detail) = resp.proxies.get(&name) {
                let delay_ms = detail
                    .history
                    .as_ref()
                    .and_then(|h| h.last())
                    .map(|d| d.delay)
                    .filter(|&d| d > 0);
                nodes.push(ProxyNode {
                    name,
                    proto: detail.kind.clone(),
                    delay_ms,
                    group: selector_name.clone(),
                });
            }
        }
        Ok((selector_name, active_now, nodes))
    }

    /// Fetch ALL proxy groups (Selector / URLTest / Fallback) and all node details from Mihomo.
    pub async fn get_proxies_snapshot(&self) -> Result<ProxiesSnapshot> {
        #[derive(Deserialize)]
        struct Resp {
            proxies: HashMap<String, ProxyDetail>,
        }
        #[derive(Deserialize)]
        struct ProxyDetail {
            #[serde(rename = "type")]
            kind: String,
            now: Option<String>,
            all: Option<Vec<String>>,
            history: Option<Vec<DelayItem>>,
        }
        #[derive(Deserialize)]
        struct DelayItem {
            delay: u32,
        }

        let resp: Resp = self
            .auth(self.http.get(format!("{}/proxies", self.base_url)))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let mut nodes = HashMap::new();
        let mut groups = Vec::new();

        // Collect all nodes & groups
        for (name, detail) in &resp.proxies {
            let delay_ms = detail
                .history
                .as_ref()
                .and_then(|h| h.last())
                .map(|d| d.delay)
                .filter(|&d| d > 0);
            nodes.insert(
                name.clone(),
                ProxyNode {
                    name: name.clone(),
                    proto: detail.kind.clone(),
                    delay_ms,
                    group: String::new(),
                },
            );
            if let Some(all) = &detail.all {
                if name != "GLOBAL"
                    && matches!(
                        detail.kind.as_str(),
                        "Selector" | "URLTest" | "Fallback" | "LoadBalance"
                    )
                {
                    groups.push(ProxyGroup {
                        name: name.clone(),
                        kind: detail.kind.clone(),
                        now: detail.now.clone().unwrap_or_default(),
                        all: all.clone(),
                    });
                }
            }
        }

        // Preserve the EXACT `proxy-groups` order from the user's YAML config via Mihomo's `GLOBAL.all` list!
        let global_order: HashMap<String, usize> = resp
            .proxies
            .get("GLOBAL")
            .and_then(|g| g.all.as_ref())
            .map(|all| {
                all.iter()
                    .enumerate()
                    .map(|(i, name)| (name.clone(), i))
                    .collect()
            })
            .unwrap_or_default();

        groups.sort_by(|a, b| {
            let idx_a = global_order.get(&a.name).copied().unwrap_or(usize::MAX);
            let idx_b = global_order.get(&b.name).copied().unwrap_or(usize::MAX);
            idx_a.cmp(&idx_b).then_with(|| a.name.cmp(&b.name))
        });

        Ok(ProxiesSnapshot { groups, nodes })
    }

    pub async fn reload_config(&self, config_path: &Path) -> Result<()> {
        self.auth(self.http.put(format!("{}/configs?force=true", self.base_url)))
            .json(&serde_json::json!({ "path": config_path.to_string_lossy() }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn patch_mixed_port(&self, port: u16) -> Result<()> {
        self.auth(self.http.patch(format!("{}/configs", self.base_url)))
            .json(&serde_json::json!({ "mixed-port": port }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn close_connection(&self, id: &str) -> Result<()> {
        let url = format!("{}/connections/{}", self.base_url, urlencoding::encode(id));
        self.auth(self.http.delete(url))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn close_all_connections(&self) -> Result<()> {
        self.auth(self.http.delete(format!("{}/connections", self.base_url)))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn select_proxy(&self, group: &str, node: &str) -> Result<()> {
        let url = format!("{}/proxies/{}", self.base_url, urlencoding::encode(group));
        self.auth(self.http.put(url))
            .json(&serde_json::json!({ "name": node }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn test_delay(&self, node: &str, test_url: &str) -> Result<u32> {
        #[derive(Deserialize)]
        struct DelayResp {
            delay: u32,
        }
        let target = if test_url.trim().is_empty() {
            "http://www.gstatic.com/generate_204"
        } else {
            test_url.trim()
        };
        let url = format!(
            "{}/proxies/{}/delay?timeout=5000&url={}",
            self.base_url,
            urlencoding::encode(node),
            urlencoding::encode(target),
        );
        let resp: DelayResp = self
            .auth(self.http.get(url))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp.delay)
    }

    pub async fn patch_mode(&self, mode: RoutingMode) -> Result<()> {
        self.auth(self.http.patch(format!("{}/configs", self.base_url)))
            .json(&serde_json::json!({ "mode": mode.as_mihomo_str() }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn patch_tun(&self, enable: bool) -> Result<()> {
        self.auth(self.http.patch(format!("{}/configs", self.base_url)))
            .json(&serde_json::json!({ "tun": { "enable": enable } }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn patch_sniffer(&self, enable: bool) -> Result<()> {
        self.auth(self.http.patch(format!("{}/configs", self.base_url)))
            .json(&serde_json::json!({ "sniffer": { "enable": enable, "parse-pure-ip": true } }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn patch_allow_lan(&self, allow_lan: bool) -> Result<()> {
        self.auth(self.http.patch(format!("{}/configs", self.base_url)))
            .json(&serde_json::json!({ "allow-lan": allow_lan }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn get_connections(&self) -> Result<ConnectionsSnapshot> {
        #[derive(Deserialize)]
        struct Resp {
            #[serde(rename = "downloadTotal", default)]
            download_total: u64,
            #[serde(rename = "uploadTotal", default)]
            upload_total: u64,
            #[serde(default)]
            connections: Option<Vec<Conn>>,
        }
        #[derive(Deserialize)]
        struct Conn {
            #[serde(default)]
            id: String,
            #[serde(default)]
            upload: u64,
            #[serde(default)]
            download: u64,
            #[serde(default)]
            chains: Vec<String>,
            metadata: Meta,
        }
        #[derive(Deserialize)]
        struct Meta {
            #[serde(default)]
            host: String,
            #[serde(rename = "destinationIP", default)]
            dest_ip: String,
            #[serde(rename = "destinationPort", default)]
            dest_port: String,
        }

        let resp: Resp = self
            .auth(self.http.get(format!("{}/connections", self.base_url)))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let list = resp.connections.unwrap_or_default();
        let active_count = list.len();
        let items = list
            .into_iter()
            .take(16)
            .map(|c| {
                let target = if !c.metadata.host.is_empty() {
                    c.metadata.host
                } else {
                    c.metadata.dest_ip
                };
                let host = if c.metadata.dest_port.is_empty() {
                    target
                } else {
                    format!("{target}:{}", c.metadata.dest_port)
                };
                let chain = c.chains.first().cloned().unwrap_or_else(|| "DIRECT".into());
                ConnectionItem {
                    id: c.id,
                    host,
                    chain,
                    total_bytes: c.upload.saturating_add(c.download),
                }
            })
            .collect();

        Ok(ConnectionsSnapshot {
            download_total: resp.download_total,
            upload_total: resp.upload_total,
            active_count,
            items,
        })
    }

    pub async fn wait_until_ready(&self, max_wait_ms: u64) -> Option<String> {
        let start = std::time::Instant::now();
        while start.elapsed().as_millis() < max_wait_ms as u128 {
            if let Ok(ver) = self.get_version().await {
                return Some(ver);
            }
            tokio::time::sleep(std::time::Duration::from_millis(180)).await;
        }
        None
    }

    pub fn spawn_traffic_stream(
        &self,
        tx: mpsc::Sender<TrafficTick>,
        cancel: Arc<AtomicBool>,
    ) -> JoinHandle<()> {
        let mut url = format!("{}/traffic", self.ws_base);
        if !self.secret.is_empty() {
            url.push_str(&format!("?token={}", urlencoding::encode(&self.secret)));
        }
        tokio::spawn(async move {
            #[derive(Deserialize)]
            struct RawTraffic {
                up: u64,
                down: u64,
            }
            let mut backoff_secs = 2u64;
            loop {
                if cancel.load(Ordering::Relaxed) || tx.is_closed() {
                    break;
                }
                if let Ok((mut ws, _)) = connect_async(&url).await {
                    backoff_secs = 2;
                    while let Some(Ok(msg)) = ws.next().await {
                        if cancel.load(Ordering::Relaxed) {
                            let _ = ws.close(None).await;
                            return;
                        }
                        if let Ok(text) = msg.into_text() {
                            if let Ok(t) = serde_json::from_str::<RawTraffic>(&text) {
                                if tx
                                    .send(TrafficTick {
                                        up_bytes: t.up,
                                        down_bytes: t.down,
                                    })
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                        }
                    }
                } else {
                    warn!("Mihomo traffic WebSocket retrying in {backoff_secs}s: {url}");
                }
                if cancel.load(Ordering::Relaxed) || tx.is_closed() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(15);
            }
        })
    }

    pub fn spawn_logs_stream(
        &self,
        tx: mpsc::Sender<LogEntry>,
        cancel: Arc<AtomicBool>,
    ) -> JoinHandle<()> {
        let mut url = format!("{}/logs?level=info", self.ws_base);
        if !self.secret.is_empty() {
            url.push_str(&format!("&token={}", urlencoding::encode(&self.secret)));
        }
        tokio::spawn(async move {
            #[derive(Deserialize)]
            struct RawLog {
                #[serde(rename = "type")]
                level: String,
                payload: String,
            }
            let mut backoff_secs = 2u64;
            loop {
                if cancel.load(Ordering::Relaxed) || tx.is_closed() {
                    break;
                }
                if let Ok((mut ws, _)) = connect_async(&url).await {
                    backoff_secs = 2;
                    while let Some(Ok(msg)) = ws.next().await {
                        if cancel.load(Ordering::Relaxed) {
                            let _ = ws.close(None).await;
                            return;
                        }
                        if let Ok(text) = msg.into_text() {
                            if let Ok(l) = serde_json::from_str::<RawLog>(&text) {
                                let entry = LogEntry {
                                    time: chrono::Local::now().format("%H:%M:%S").to_string(),
                                    level: l.level.to_uppercase(),
                                    payload: l.payload,
                                };
                                if tx.send(entry).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
                if cancel.load(Ordering::Relaxed) || tx.is_closed() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(15);
            }
        })
    }
}
