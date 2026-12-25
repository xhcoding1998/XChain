use chrono::Local;
use reqwest::{Client, Proxy, redirect::Policy};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeStatus {
    Available,
    Partial,
    Blocked,
    Failed,
}

impl ProbeStatus {
    pub fn as_code(self) -> i32 {
        match self {
            Self::Available => 0,
            Self::Partial => 1,
            Self::Blocked => 2,
            Self::Failed => 3,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ServiceProbe {
    pub name: String,
    pub status: ProbeStatus,
    pub detail: String,
    pub delay_ms: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct NetworkReport {
    pub via_proxy: bool,
    pub active_node: Option<String>,
    pub exit_ip: String,
    pub location: String,
    pub isp: String,
    pub services: Vec<ServiceProbe>,
    pub checked_at: String,
}

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const BLOCKED_AI: &[&str] = &["CN", "HK", "MO", "RU", "BY", "IR", "KP", "SY", "CU"];

fn build_client(proxy_port: Option<u16>, follow_redirects: bool) -> Client {
    let mut b = Client::builder()
        .connect_timeout(Duration::from_secs(7))
        .timeout(Duration::from_secs(9))
        .user_agent(UA)
        .redirect(if follow_redirects {
            Policy::limited(5)
        } else {
            Policy::none()
        });
    if let Some(port) = proxy_port {
        if let Ok(p) = Proxy::all(format!("http://127.0.0.1:{port}")) {
            b = b.proxy(p);
        }
    } else {
        b = b.no_proxy();
    }
    b.build().unwrap_or_else(|_| Client::new())
}

pub async fn inspect_network(
    proxy_port: Option<u16>,
    active_node: Option<String>,
) -> NetworkReport {
    let via_proxy = proxy_port.is_some();
    let client = build_client(proxy_port, true);
    let no_redir = build_client(proxy_port, false);

    let (geo, p_chatgpt, p_claude, p_gemini, p_google, p_youtube, p_netflix) = tokio::join!(
        fetch_exit_geo(&client),
        probe_cf_ai(&client, "ChatGPT", "https://chatgpt.com/cdn-cgi/trace"),
        probe_cf_ai(&client, "Claude", "https://claude.ai/cdn-cgi/trace"),
        probe_gemini(&no_redir),
        probe_204(&client, "Google", "https://www.gstatic.com/generate_204"),
        probe_204(&client, "YouTube", "https://www.youtube.com/generate_204"),
        probe_netflix(&no_redir),
    );

    NetworkReport {
        via_proxy,
        active_node,
        exit_ip: geo.0,
        location: geo.1,
        isp: geo.2,
        services: vec![p_chatgpt, p_claude, p_gemini, p_google, p_youtube, p_netflix],
        checked_at: Local::now().format("%H:%M:%S").to_string(),
    }
}

async fn fetch_exit_geo(client: &Client) -> (String, String, String) {
    // Primary: ipwho.is
    if let Ok(resp) = client.get("https://ipwho.is/").send().await {
        if resp.status().is_success() {
            if let Ok(obj) = resp.json::<Value>().await {
                if obj.get("success").and_then(|v| v.as_bool()).unwrap_or(true) {
                    if let Some(ip) = obj.get("ip").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        let code = obj.get("country_code").and_then(|v| v.as_str()).unwrap_or("");
                        let country = obj.get("country").and_then(|v| v.as_str()).unwrap_or("");
                        let city = obj.get("city").and_then(|v| v.as_str()).unwrap_or("");
                        let isp = obj
                            .pointer("/connection/isp")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .or_else(|| obj.pointer("/connection/org").and_then(|v| v.as_str()))
                            .unwrap_or("未知运营商");
                        let parts: Vec<&str> = [code, country, city]
                            .into_iter()
                            .filter(|s| !s.is_empty())
                            .collect();
                        let loc = if parts.is_empty() {
                            "未知地区".to_string()
                        } else {
                            parts.join(" · ")
                        };
                        return (ip.to_string(), loc, isp.to_string());
                    }
                }
            }
        }
    }

    // Fallback 1: api.ip.sb/geoip
    if let Ok(resp) = client.get("https://api.ip.sb/geoip").send().await {
        if resp.status().is_success() {
            if let Ok(obj) = resp.json::<Value>().await {
                if let Some(ip) = obj.get("ip").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    let code = obj.get("country_code").and_then(|v| v.as_str()).unwrap_or("");
                    let country = obj.get("country").and_then(|v| v.as_str()).unwrap_or("");
                    let city = obj.get("city").and_then(|v| v.as_str()).unwrap_or("");
                    let isp = obj
                        .get("isp")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .or_else(|| obj.get("organization").and_then(|v| v.as_str()))
                        .unwrap_or("未知运营商");
                    let parts: Vec<&str> = [code, country, city]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect();
                    return (
                        ip.to_string(),
                        if parts.is_empty() { "未知地区".into() } else { parts.join(" · ") },
                        isp.to_string(),
                    );
                }
            }
        }
    }

    // Fallback 2: Cloudflare trace
    if let Ok(resp) = client.get("https://1.1.1.1/cdn-cgi/trace").send().await {
        if let Ok(txt) = resp.text().await {
            let map = parse_trace(&txt);
            if let Some(ip) = map.get("ip").filter(|s| !s.is_empty()) {
                let loc = map.get("loc").cloned().unwrap_or_else(|| "未知地区".into());
                return (ip.clone(), loc, "Cloudflare Trace".into());
            }
        }
    }

    ("获取失败".into(), "请检查网络连接".into(), "--".into())
}

async fn probe_cf_ai(client: &Client, name: &str, url: &str) -> ServiceProbe {
    let t0 = Instant::now();
    match client.get(url).send().await {
        Ok(resp) => {
            let ms = t0.elapsed().as_millis().max(1) as u32;
            if !resp.status().is_success() {
                return ServiceProbe {
                    name: name.into(),
                    status: ProbeStatus::Blocked,
                    detail: format!("HTTP {}", resp.status().as_u16()),
                    delay_ms: Some(ms),
                };
            }
            let body = resp.text().await.unwrap_or_default();
            let loc = parse_trace(&body)
                .get("loc")
                .map(|s| s.to_uppercase())
                .unwrap_or_default();
            if loc.is_empty() {
                ServiceProbe { name: name.into(), status: ProbeStatus::Available, detail: "可访问".into(), delay_ms: Some(ms) }
            } else if BLOCKED_AI.contains(&loc.as_str()) {
                ServiceProbe { name: name.into(), status: ProbeStatus::Blocked, detail: format!("地区受限 ({loc})"), delay_ms: Some(ms) }
            } else {
                ServiceProbe { name: name.into(), status: ProbeStatus::Available, detail: format!("已解锁 ({loc})"), delay_ms: Some(ms) }
            }
        }
        Err(_) => ServiceProbe { name: name.into(), status: ProbeStatus::Failed, detail: "连接超时".into(), delay_ms: None },
    }
}

async fn probe_gemini(no_redir: &Client) -> ServiceProbe {
    let t0 = Instant::now();
    match no_redir.get("https://gemini.google.com/app").send().await {
        Ok(resp) => {
            let ms = t0.elapsed().as_millis().max(1) as u32;
            let code = resp.status().as_u16();
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_lowercase();
            if loc.contains("unavailable") || loc.contains("faq") {
                ServiceProbe { name: "Gemini".into(), status: ProbeStatus::Blocked, detail: "地区受限".into(), delay_ms: Some(ms) }
            } else if (200..400).contains(&code) {
                ServiceProbe { name: "Gemini".into(), status: ProbeStatus::Available, detail: "已解锁".into(), delay_ms: Some(ms) }
            } else {
                ServiceProbe { name: "Gemini".into(), status: ProbeStatus::Blocked, detail: format!("HTTP {code}"), delay_ms: Some(ms) }
            }
        }
        Err(_) => ServiceProbe { name: "Gemini".into(), status: ProbeStatus::Failed, detail: "连接超时".into(), delay_ms: None },
    }
}

async fn probe_204(client: &Client, name: &str, url: &str) -> ServiceProbe {
    let t0 = Instant::now();
    match client.get(url).send().await {
        Ok(resp) => {
            let ms = t0.elapsed().as_millis().max(1) as u32;
            if resp.status().as_u16() == 204 || resp.status().is_success() {
                ServiceProbe { name: name.into(), status: ProbeStatus::Available, detail: "正常直通".into(), delay_ms: Some(ms) }
            } else {
                ServiceProbe { name: name.into(), status: ProbeStatus::Blocked, detail: format!("HTTP {}", resp.status().as_u16()), delay_ms: Some(ms) }
            }
        }
        Err(_) => ServiceProbe { name: name.into(), status: ProbeStatus::Failed, detail: "连接超时".into(), delay_ms: None },
    }
}

async fn probe_netflix(no_redir: &Client) -> ServiceProbe {
    let t0 = Instant::now();
    match no_redir
        .get("https://www.netflix.com/title/81280792")
        .header("Accept-Language", "en-US,en;q=0.9")
        .send()
        .await
    {
        Ok(resp) => {
            let ms = t0.elapsed().as_millis().max(1) as u32;
            let code = resp.status().as_u16();
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_lowercase();
            if code == 200 || ((301..=302).contains(&code) && loc.contains("/title/")) {
                ServiceProbe { name: "Netflix".into(), status: ProbeStatus::Available, detail: "完整解锁".into(), delay_ms: Some(ms) }
            } else if code == 404 {
                ServiceProbe { name: "Netflix".into(), status: ProbeStatus::Partial, detail: "仅自制剧".into(), delay_ms: Some(ms) }
            } else if code == 403 {
                ServiceProbe { name: "Netflix".into(), status: ProbeStatus::Blocked, detail: "地区受限".into(), delay_ms: Some(ms) }
            } else {
                ServiceProbe { name: "Netflix".into(), status: ProbeStatus::Partial, detail: format!("HTTP {code}"), delay_ms: Some(ms) }
            }
        }
        Err(_) => ServiceProbe { name: "Netflix".into(), status: ProbeStatus::Failed, detail: "连接超时".into(), delay_ms: None },
    }
}

fn parse_trace(raw: &str) -> HashMap<String, String> {
    raw.lines()
        .filter_map(|line| {
            let (k, v) = line.split_once('=')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}
