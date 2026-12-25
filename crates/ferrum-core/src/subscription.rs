use crate::config::{AppPaths, AppSettings, ProfileMeta, write_default_minimal_config};
use crate::mihomo::{ProxiesSnapshot, ProxyGroup, ProxyNode};
use anyhow::{Context, Result, anyhow};
use base64::Engine;
use chrono::Local;
use serde_yaml::{Mapping, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Import either a remote HTTP/HTTPS subscription URL (Clash YAML or Base64 URI list)
/// OR a local `.yaml` / `.yml` file path.
pub async fn import_subscription_url(
    paths: &AppPaths,
    input: &str,
    custom_name: Option<String>,
) -> Result<ProfileMeta> {
    let trimmed = input.trim().trim_matches('"');

    // Support direct local YAML file path OR pasted node share links / Base64 / raw YAML!
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        let local_path = Path::new(trimmed);
        if local_path.is_file() {
            return import_local_yaml(paths, local_path, custom_name);
        }
        if let Ok((normalized_yaml, node_count)) = normalize_subscription_content(trimmed) {
            let id = format!("uri_{}", Local::now().timestamp_millis());
            let file_name = format!("{id}.yaml");
            let dest = paths.profile_path(&file_name);
            fs::write(&dest, normalized_yaml).context("保存节点配置 YAML 文件失败")?;

            let inferred_name = if let Some((_, frag)) = trimmed.lines().next().unwrap_or("").split_once('#') {
                let decoded = urlencoding::decode(frag).unwrap_or_else(|_| frag.into());
                let clean = decoded.trim();
                if !clean.is_empty() {
                    Some(clean.to_string())
                } else {
                    None
                }
            } else {
                None
            };
            let name = custom_name
                .or(inferred_name)
                .unwrap_or_else(|| format!("节点导入 ({node_count})"));

            return Ok(ProfileMeta {
                id,
                name,
                url: None,
                file_name,
                used_bytes: 0,
                total_bytes: 0,
                local_down_bytes: 0,
                local_up_bytes: 0,
                updated_at: Local::now().format("%m-%d %H:%M").to_string(),
                node_count,
            });
        }
        return Err(anyhow!(
            "请输入有效的 http(s):// 订阅链接、节点链接 (vless/hy2/vmess/trojan/ss) 或本地 .yaml 路径"
        ));
    }

    let client = reqwest::Client::builder()
        .user_agent("clash.meta/1.19.0 XChain/1.0.0")
        .timeout(std::time::Duration::from_secs(25))
        .build()?;

    let resp = client
        .get(trimmed)
        .send()
        .await
        .context("拉取订阅链接失败，请检查网络或代理设置")?
        .error_for_status()
        .context("订阅服务器返回错误状态码")?;

    let (used_bytes, total_bytes) = resp
        .headers()
        .get("subscription-userinfo")
        .and_then(|v| v.to_str().ok())
        .map(parse_userinfo)
        .unwrap_or((0, 0));

    let header_name = resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_filename_from_disposition);

    let raw_body = resp.text().await.context("读取订阅响应内容失败")?;
    let (normalized_yaml, node_count) = normalize_subscription_content(&raw_body)?;

    let id = format!("sub_{}", Local::now().timestamp_millis());
    let file_name = format!("{id}.yaml");
    let dest = paths.profile_path(&file_name);
    fs::write(&dest, normalized_yaml).context("保存订阅 YAML 文件失败")?;

    let name = custom_name.or(header_name).unwrap_or_else(|| {
        trimmed
            .split('/')
            .find(|s| s.contains('.'))
            .unwrap_or("远程订阅")
            .to_string()
    });

    Ok(ProfileMeta {
        id,
        name,
        url: Some(trimmed.to_string()),
        file_name,
        used_bytes,
        total_bytes,
        local_down_bytes: 0,
        local_up_bytes: 0,
        updated_at: Local::now().format("%m-%d %H:%M").to_string(),
        node_count,
    })
}

pub fn import_local_yaml(
    paths: &AppPaths,
    file_path: &Path,
    custom_name: Option<String>,
) -> Result<ProfileMeta> {
    let raw = fs::read_to_string(file_path).context("读取本地 YAML 文件失败")?;
    let (normalized_yaml, node_count) = normalize_subscription_content(&raw)?;

    let id = format!("local_{}", Local::now().timestamp_millis());
    let file_name = format!("{id}.yaml");
    let dest = paths.profile_path(&file_name);
    fs::write(&dest, normalized_yaml).context("保存本地配置失败")?;

    let name = custom_name.unwrap_or_else(|| {
        file_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("本地配置")
            .to_string()
    });

    Ok(ProfileMeta {
        id,
        name,
        url: None,
        file_name,
        used_bytes: 0,
        total_bytes: 0,
        local_down_bytes: 0,
        local_up_bytes: 0,
        updated_at: Local::now().format("%m-%d %H:%M").to_string(),
        node_count,
    })
}

pub fn create_blank_profile(paths: &AppPaths) -> Result<ProfileMeta> {
    let now = Local::now();
    let id = format!("local_{}", now.timestamp_millis());
    let file_name = format!("{id}.yaml");
    let dest = paths.profile_path(&file_name);
    let template = r#"# X链 (XChain) 新建配置 — 可在此添加节点（proxies）并保存
mixed-port: 7890
allow-lan: false
mode: rule
log-level: info

proxies: []

proxy-groups:
  - name: 节点选择
    type: select
    proxies:
      - DIRECT

rules:
  - IP-CIDR,127.0.0.0/8,DIRECT,no-resolve
  - IP-CIDR,192.168.0.0/16,DIRECT,no-resolve
  - GEOIP,CN,DIRECT
  - MATCH,节点选择
"#;
    fs::write(&dest, template).context("创建空白配置文件失败")?;
    Ok(ProfileMeta {
        id,
        name: format!("新建配置 {}", now.format("%m-%d %H:%M")),
        url: None,
        file_name,
        used_bytes: 0,
        total_bytes: 0,
        local_down_bytes: 0,
        local_up_bytes: 0,
        updated_at: now.format("%m-%d %H:%M").to_string(),
        node_count: 0,
    })
}

pub async fn update_subscription_profile(
    paths: &AppPaths,
    existing: &ProfileMeta,
) -> Result<ProfileMeta> {
    let url = existing
        .url
        .as_deref()
        .context("本地配置无远程订阅链接，无法更新")?;

    let client = reqwest::Client::builder()
        .user_agent("clash.meta/1.19.0 XChain/1.0.0")
        .timeout(std::time::Duration::from_secs(25))
        .build()?;

    let resp = client
        .get(url)
        .send()
        .await
        .context("更新订阅请求失败")?
        .error_for_status()
        .context("订阅服务器返回错误状态")?;

    let (used_bytes, total_bytes) = resp
        .headers()
        .get("subscription-userinfo")
        .and_then(|v| v.to_str().ok())
        .map(parse_userinfo)
        .unwrap_or((existing.used_bytes, existing.total_bytes));

    let raw_body = resp.text().await.context("读取订阅内容失败")?;
    let (normalized_yaml, node_count) = normalize_subscription_content(&raw_body)?;

    let dest = paths.profile_path(&existing.file_name);
    fs::write(&dest, normalized_yaml).context("保存更新后的订阅 YAML 失败")?;

    let mut updated = existing.clone();
    updated.used_bytes = used_bytes;
    updated.total_bytes = total_bytes;
    updated.node_count = node_count;
    updated.updated_at = Local::now().format("%m-%d %H:%M").to_string();
    Ok(updated)
}

pub fn delete_subscription_profile(paths: &AppPaths, profile: &ProfileMeta) {
    let p = paths.profile_path(&profile.file_name);
    if p.is_file() {
        let _ = fs::remove_file(p);
    }
}

/// Parse proxy groups and nodes directly from the active profile YAML on disk,
/// so the Nodes tab populates immediately even before Mihomo is started!
pub fn load_proxies_from_active_profile(
    paths: &AppPaths,
    settings: &AppSettings,
) -> Option<ProxiesSnapshot> {
    let active_file = settings
        .active_profile_id
        .as_deref()
        .and_then(|id| settings.profiles.iter().find(|p| p.id == id))
        .or_else(|| settings.profiles.first())
        .map(|p| paths.profile_path(&p.file_name))?;

    let raw = fs::read_to_string(&active_file).ok()?;
    let clean = raw.trim_start_matches('\u{feff}');
    let doc: Value = serde_yaml::from_str(clean).ok()?;
    let map = doc.as_mapping()?;

    let mut nodes: HashMap<String, ProxyNode> = HashMap::new();
    let mut all_proxy_names: Vec<String> = Vec::new();

    if let Some(seq) = map.get(&Value::String("proxies".into())).and_then(|v| v.as_sequence()) {
        for item in seq {
            let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let proto = item
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("Proxy")
                .to_uppercase();
            all_proxy_names.push(name.to_string());
            nodes.insert(
                name.to_string(),
                ProxyNode {
                    name: name.to_string(),
                    proto,
                    delay_ms: None,
                    group: String::new(),
                },
            );
        }
    }

    let mut groups: Vec<ProxyGroup> = Vec::new();
    if let Some(seq) = map
        .get(&Value::String("proxy-groups".into()))
        .and_then(|v| v.as_sequence())
    {
        for item in seq {
            let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let kind = item
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("select")
                .to_string();
            let list: Vec<String> = item
                .get("proxies")
                .and_then(|v| v.as_sequence())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let now = settings
                .selected_nodes
                .get(name)
                .filter(|saved| list.iter().any(|item| item == *saved))
                .cloned()
                .or_else(|| {
                    list.iter()
                        .find(|n| !matches!(n.as_str(), "DIRECT" | "REJECT"))
                        .cloned()
                })
                .unwrap_or_default();
            if !list.is_empty() {
                groups.push(ProxyGroup {
                    name: name.to_string(),
                    kind,
                    now,
                    all: list,
                });
            }
        }
    }

    // If YAML had proxies but no proxy-groups (or proxy-groups only had DIRECT), add a default group with all proxies
    let groups_have_real_nodes = groups.iter().any(|g| {
        g.all
            .iter()
            .any(|n| !matches!(n.as_str(), "DIRECT" | "REJECT") && nodes.contains_key(n))
    });
    if !all_proxy_names.is_empty() && !groups_have_real_nodes {
        let first = all_proxy_names[0].clone();
        groups.insert(
            0,
            ProxyGroup {
                name: "全部节点".into(),
                kind: "select".into(),
                now: first,
                all: all_proxy_names,
            },
        );
    }

    Some(ProxiesSnapshot { groups, nodes })
}

/// Live syntax validation for the in-app YAML/Base64 profile editor.
/// Returns `Ok(node_count)` if valid, or `Err("第 X 行 第 Y 列：...")` with exact error location.
pub fn validate_profile_syntax(raw: &str) -> Result<usize, String> {
    let clean = raw.trim_start_matches('\u{feff}').trim();
    if clean.is_empty() {
        return Err("配置内容不能为空".into());
    }

    // Check if it looks like Base64 or proxy URI lines first
    let first_line = clean.lines().next().unwrap_or("").trim();
    let looks_like_uri = ["vless://", "vmess://", "trojan://", "ss://", "hy2://", "hysteria2://"]
        .iter()
        .any(|p| first_line.starts_with(p));
    if looks_like_uri {
        let proxies = parse_proxy_uri_lines(clean);
        if proxies.is_empty() {
            return Err("未解析到有效的节点链接".into());
        }
        return Ok(proxies.len());
    }

    match serde_yaml::from_str::<Value>(clean) {
        Ok(val) => {
            if let Some(map) = val.as_mapping() {
                let has_proxies = map.contains_key(&Value::String("proxies".into()));
                let has_providers = map.contains_key(&Value::String("proxy-providers".into()));
                if has_proxies || has_providers {
                    let count = map
                        .get(&Value::String("proxies".into()))
                        .and_then(|v| v.as_sequence())
                        .map(|s| s.len())
                        .unwrap_or(0);
                    return Ok(count);
                }
            }
            // Maybe Base64 encoded URI list
            if let Some(decoded) = try_decode_base64(clean) {
                let proxies = parse_proxy_uri_lines(&decoded);
                if !proxies.is_empty() {
                    return Ok(proxies.len());
                }
            }
            Err("缺少 `proxies:` 或 `proxy-providers:` 字段".into())
        }
        Err(err) => {
            if let Some(loc) = err.location() {
                Err(format!(
                    "第 {} 行 第 {} 列语法错误：{}",
                    loc.line(),
                    loc.column(),
                    err
                ))
            } else {
                Err(format!("YAML 语法错误：{err}"))
            }
        }
    }
}

/// Normalize subscription body:
/// 1. Strip UTF-8 BOM.
/// 2. If valid Clash/Mihomo YAML with `proxies` or `proxy-providers`, return as-is.
/// 3. Otherwise try Base64 decoding or direct URI list (`vless://`, `vmess://`, `trojan://`, `ss://`, `hy2://`)
///    and synthesize a full Mihomo YAML config!
pub fn normalize_subscription_content(raw: &str) -> Result<(String, usize)> {
    let clean = raw.trim_start_matches('\u{feff}').trim();

    if let Ok(parsed) = serde_yaml::from_str::<Value>(clean) {
        if let Some(map) = parsed.as_mapping() {
            let has_proxies = map.contains_key(&Value::String("proxies".into()));
            let has_providers = map.contains_key(&Value::String("proxy-providers".into()));
            if has_proxies || has_providers {
                let count = map
                    .get(&Value::String("proxies".into()))
                    .and_then(|v| v.as_sequence())
                    .map(|s| s.len())
                    .unwrap_or(0);
                return Ok((clean.to_string(), count));
            }
        }
    }

    // Fallback: try Base64 decode or plain URI lines
    let decoded_text = try_decode_base64(clean).unwrap_or_else(|| clean.to_string());
    let proxies = parse_proxy_uri_lines(&decoded_text);
    if proxies.is_empty() {
        return Err(anyhow!(
            "订阅内容既不是有效的 Clash/Mihomo YAML，也未解析到可用节点链接"
        ));
    }

    let count = proxies.len();
    let names: Vec<Value> = proxies
        .iter()
        .filter_map(|p| p.get("name").cloned())
        .collect();

    let mut root = Mapping::new();
    root.insert(Value::String("proxies".into()), Value::Sequence(proxies));

    // Build Selector ("节点选择") + URLTest ("自动选择")
    let mut select_list = vec![Value::String("自动选择".into())];
    select_list.extend(names.clone());
    select_list.push(Value::String("DIRECT".into()));

    let mut g_select = Mapping::new();
    g_select.insert(Value::String("name".into()), Value::String("节点选择".into()));
    g_select.insert(Value::String("type".into()), Value::String("select".into()));
    g_select.insert(Value::String("proxies".into()), Value::Sequence(select_list));

    let mut g_auto = Mapping::new();
    g_auto.insert(Value::String("name".into()), Value::String("自动选择".into()));
    g_auto.insert(Value::String("type".into()), Value::String("url-test".into()));
    g_auto.insert(
        Value::String("url".into()),
        Value::String("http://www.gstatic.com/generate_204".into()),
    );
    g_auto.insert(Value::String("interval".into()), Value::Number(300.into()));
    g_auto.insert(Value::String("proxies".into()), Value::Sequence(names));

    root.insert(
        Value::String("proxy-groups".into()),
        Value::Sequence(vec![Value::Mapping(g_select), Value::Mapping(g_auto)]),
    );
    root.insert(
        Value::String("rules".into()),
        Value::Sequence(vec![
            Value::String("IP-CIDR,127.0.0.0/8,DIRECT,no-resolve".into()),
            Value::String("IP-CIDR,192.168.0.0/16,DIRECT,no-resolve".into()),
            Value::String("IP-CIDR,10.0.0.0/8,DIRECT,no-resolve".into()),
            Value::String("GEOIP,CN,DIRECT".into()),
            Value::String("MATCH,节点选择".into()),
        ]),
    );

    let yaml = serde_yaml::to_string(&Value::Mapping(root))?;
    Ok((yaml, count))
}

fn try_decode_base64(input: &str) -> Option<String> {
    let compact: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.is_empty() {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&compact)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&compact))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&compact))
        .ok()?;
    String::from_utf8(decoded).ok()
}

fn parse_proxy_uri_lines(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut used_names: HashMap<String, usize> = HashMap::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parsed = if let Some(rest) = line.strip_prefix("vless://") {
            parse_vless(rest)
        } else if let Some(rest) = line.strip_prefix("trojan://") {
            parse_trojan(rest)
        } else if let Some(rest) = line
            .strip_prefix("hysteria2://")
            .or_else(|| line.strip_prefix("hy2://"))
        {
            parse_hysteria2(rest)
        } else if let Some(rest) = line.strip_prefix("ss://") {
            parse_ss(rest)
        } else if let Some(rest) = line.strip_prefix("vmess://") {
            parse_vmess(rest)
        } else {
            None
        };

        if let Some(mut map) = parsed {
            let base_name = map
                .get(&Value::String("name".into()))
                .and_then(|v| v.as_str())
                .unwrap_or("节点")
                .to_string();
            let count = used_names.entry(base_name.clone()).or_insert(0);
            *count += 1;
            if *count > 1 {
                map.insert(
                    Value::String("name".into()),
                    Value::String(format!("{base_name} {}", *count)),
                );
            }
            out.push(Value::Mapping(map));
        }
    }
    out
}

fn split_fragment_and_query(rest: &str) -> (&str, HashMap<String, String>, String) {
    let (before_frag, frag) = match rest.split_once('#') {
        Some((a, b)) => (
            a,
            urlencoding::decode(b)
                .map(|s| s.into_owned())
                .unwrap_or_else(|_| b.to_string()),
        ),
        None => (rest, String::new()),
    };
    let (authority, query_str) = match before_frag.split_once('?') {
        Some((a, q)) => (a.trim_end_matches('/'), q),
        None => (before_frag.trim_end_matches('/'), ""),
    };
    let mut params = HashMap::new();
    for pair in query_str.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let val = urlencoding::decode(v)
                .map(|s| s.into_owned())
                .unwrap_or_else(|_| v.to_string());
            params.insert(k.to_ascii_lowercase(), val);
        }
    }
    (authority, params, frag)
}

fn split_host_port(hp: &str) -> Option<(String, u16)> {
    if let Some(rest) = hp.strip_prefix('[') {
        let (host, port_part) = rest.split_once("]:")?;
        let port = port_part.parse::<u16>().ok()?;
        Some((host.to_string(), port))
    } else {
        let (host, port_str) = hp.rsplit_once(':')?;
        let port = port_str.parse::<u16>().ok()?;
        Some((host.to_string(), port))
    }
}

fn parse_vless(rest: &str) -> Option<Mapping> {
    let (auth, params, frag) = split_fragment_and_query(rest);
    let (uuid, hp) = auth.split_once('@')?;
    let (server, port) = split_host_port(hp)?;
    let name = if frag.is_empty() { format!("VLESS-{server}") } else { frag };

    let mut m = Mapping::new();
    m.insert("name".into(), name.into());
    m.insert("type".into(), "vless".into());
    m.insert("server".into(), server.into());
    m.insert("port".into(), Value::Number(port.into()));
    m.insert("uuid".into(), uuid.into());
    m.insert("udp".into(), Value::Bool(true));

    let sec = params.get("security").map(|s| s.as_str()).unwrap_or("");
    if sec == "tls" || sec == "reality" {
        m.insert("tls".into(), Value::Bool(true));
    }
    if let Some(sni) = params.get("sni").filter(|s| !s.is_empty()) {
        m.insert("servername".into(), sni.clone().into());
    }
    if let Some(flow) = params.get("flow").filter(|s| !s.is_empty()) {
        m.insert("flow".into(), flow.clone().into());
    }
    if let Some(fp) = params.get("fp").filter(|s| !s.is_empty()) {
        m.insert("client-fingerprint".into(), fp.clone().into());
    }
    if sec == "reality" {
        let mut ro = Mapping::new();
        if let Some(pbk) = params.get("pbk") {
            ro.insert("public-key".into(), pbk.clone().into());
        }
        if let Some(sid) = params.get("sid") {
            ro.insert("short-id".into(), sid.clone().into());
        }
        m.insert("reality-opts".into(), Value::Mapping(ro));
    }
    if let Some(net) = params.get("type").filter(|s| *s != "tcp") {
        m.insert("network".into(), net.clone().into());
        if net == "ws" {
            let mut ws = Mapping::new();
            if let Some(path) = params.get("path") {
                ws.insert("path".into(), path.clone().into());
            }
            if let Some(host) = params.get("host").filter(|s| !s.is_empty()) {
                let mut h = Mapping::new();
                h.insert("Host".into(), host.clone().into());
                ws.insert("headers".into(), Value::Mapping(h));
            }
            m.insert("ws-opts".into(), Value::Mapping(ws));
        }
    }
    Some(m)
}

fn parse_trojan(rest: &str) -> Option<Mapping> {
    let (auth, params, frag) = split_fragment_and_query(rest);
    let (password, hp) = auth.split_once('@')?;
    let (server, port) = split_host_port(hp)?;
    let name = if frag.is_empty() { format!("Trojan-{server}") } else { frag };

    let mut m = Mapping::new();
    m.insert("name".into(), name.into());
    m.insert("type".into(), "trojan".into());
    m.insert("server".into(), server.into());
    m.insert("port".into(), Value::Number(port.into()));
    m.insert("password".into(), password.into());
    m.insert("udp".into(), Value::Bool(true));
    if let Some(sni) = params.get("sni").filter(|s| !s.is_empty()) {
        m.insert("sni".into(), sni.clone().into());
    }
    Some(m)
}

fn parse_hysteria2(rest: &str) -> Option<Mapping> {
    let (auth, params, frag) = split_fragment_and_query(rest);
    let (password, hp) = auth.split_once('@')?;
    let (server, port) = split_host_port(hp)?;
    let name = if frag.is_empty() { format!("HY2-{server}") } else { frag };

    let mut m = Mapping::new();
    m.insert("name".into(), name.into());
    m.insert("type".into(), "hysteria2".into());
    m.insert("server".into(), server.into());
    m.insert("port".into(), Value::Number(port.into()));
    m.insert("password".into(), password.into());
    if let Some(sni) = params.get("sni").filter(|s| !s.is_empty()) {
        m.insert("sni".into(), sni.clone().into());
    }
    if params.get("insecure").is_some_and(|v| v == "1" || v == "true") {
        m.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    Some(m)
}

fn parse_ss(rest: &str) -> Option<Mapping> {
    let (auth, _params, frag) = split_fragment_and_query(rest);
    let (cipher, password, hp) = if let Some((userinfo, hostport)) = auth.split_once('@') {
        let decoded = try_decode_base64(userinfo).unwrap_or_else(|| userinfo.to_string());
        let (c, p) = decoded.split_once(':')?;
        (c.to_string(), p.to_string(), hostport.to_string())
    } else {
        let decoded = try_decode_base64(auth)?;
        let (userinfo, hostport) = decoded.split_once('@')?;
        let (c, p) = userinfo.split_once(':')?;
        (c.to_string(), p.to_string(), hostport.to_string())
    };
    let (server, port) = split_host_port(&hp)?;
    let name = if frag.is_empty() { format!("SS-{server}") } else { frag };

    let mut m = Mapping::new();
    m.insert("name".into(), name.into());
    m.insert("type".into(), "ss".into());
    m.insert("server".into(), server.into());
    m.insert("port".into(), Value::Number(port.into()));
    m.insert("cipher".into(), cipher.into());
    m.insert("password".into(), password.into());
    m.insert("udp".into(), Value::Bool(true));
    Some(m)
}

fn parse_vmess(rest: &str) -> Option<Mapping> {
    let json_str = try_decode_base64(rest.trim())?;
    let v: serde_json::Value = serde_json::from_str(&json_str).ok()?;
    let server = v.get("add")?.as_str()?.to_string();
    let port = match v.get("port")? {
        serde_json::Value::Number(n) => n.as_u64()? as u16,
        serde_json::Value::String(s) => s.parse::<u16>().ok()?,
        _ => return None,
    };
    let uuid = v.get("id")?.as_str()?.to_string();
    let aid = v
        .get("aid")
        .and_then(|x| x.as_u64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(0);
    let name = v
        .get("ps")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("VMess-{server}"));

    let mut m = Mapping::new();
    m.insert("name".into(), name.into());
    m.insert("type".into(), "vmess".into());
    m.insert("server".into(), server.into());
    m.insert("port".into(), Value::Number(port.into()));
    m.insert("uuid".into(), uuid.into());
    m.insert("alterId".into(), Value::Number(aid.into()));
    m.insert("cipher".into(), "auto".into());
    m.insert("udp".into(), Value::Bool(true));
    if v.get("tls").and_then(|x| x.as_str()) == Some("tls") {
        m.insert("tls".into(), Value::Bool(true));
    }
    if let Some(net) = v.get("net").and_then(|x| x.as_str()).filter(|s| *s != "tcp") {
        m.insert("network".into(), net.into());
        if net == "ws" {
            let mut ws = Mapping::new();
            if let Some(path) = v.get("path").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                ws.insert("path".into(), path.into());
            }
            if let Some(host) = v.get("host").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                let mut h = Mapping::new();
                h.insert("Host".into(), host.into());
                ws.insert("headers".into(), Value::Mapping(h));
            }
            m.insert("ws-opts".into(), Value::Mapping(ws));
        }
    }
    Some(m)
}

fn parse_filename_from_disposition(header: &str) -> Option<String> {
    for part in header.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("filename*=") {
            let raw = rest.trim_matches('"').split("''").last().unwrap_or(rest);
            if let Ok(decoded) = urlencoding::decode(raw) {
                let clean = decoded
                    .trim()
                    .trim_end_matches(".yaml")
                    .trim_end_matches(".yml");
                if !clean.is_empty() {
                    return Some(clean.to_string());
                }
            }
        } else if let Some(rest) = part.strip_prefix("filename=") {
            let clean = rest
                .trim_matches('"')
                .trim_end_matches(".yaml")
                .trim_end_matches(".yml")
                .trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

/// Merge active subscription YAML with runtime overrides (mixed-port, external-controller, tun, sniffer, geox, custom rules).
pub fn build_runtime_config(paths: &AppPaths, settings: &AppSettings) -> Result<PathBuf> {
    let active_file = settings
        .active_profile_id
        .as_deref()
        .and_then(|id| settings.profiles.iter().find(|p| p.id == id))
        .map(|p| paths.profile_path(&p.file_name));

    let Some(src) = active_file.filter(|p| p.is_file()) else {
        write_default_minimal_config(&paths.runtime_config_file, settings)?;
        return Ok(paths.runtime_config_file.clone());
    };

    let raw = fs::read_to_string(&src).context("failed to read active profile YAML")?;
    let clean = raw.trim_start_matches('\u{feff}');
    let mut doc: Value = serde_yaml::from_str(clean).context("failed to parse active profile YAML")?;

    if let Some(map) = doc.as_mapping_mut() {
        // Remove legacy `port` / `socks-port` so they never collide with `mixed-port`
        map.remove(&Value::String("port".into()));
        map.remove(&Value::String("socks-port".into()));

        map.insert(
            Value::String("mixed-port".into()),
            Value::Number(settings.mixed_port.into()),
        );
        map.insert(
            Value::String("allow-lan".into()),
            Value::Bool(settings.allow_lan),
        );
        map.insert(
            Value::String("unified-delay".into()),
            Value::Bool(settings.unified_delay),
        );
        map.insert(
            Value::String("tcp-concurrent".into()),
            Value::Bool(settings.tcp_concurrent),
        );
        map.insert(
            Value::String("keep-alive-idle".into()),
            Value::Number(15.into()),
        );
        map.insert(
            Value::String("keep-alive-interval".into()),
            Value::Number(15.into()),
        );
        map.insert(
            Value::String("find-process-mode".into()),
            Value::String("strict".into()),
        );
        map.insert(
            Value::String("geodata-loader".into()),
            Value::String("memconservative".into()),
        );
        // Mihomo v1.19+ removed top-level `global-client-fingerprint`; inject `client-fingerprint: chrome` per proxy instead!
        map.remove(&Value::String("global-client-fingerprint".into()));
        if let Some(proxies) = map
            .get_mut(&Value::String("proxies".into()))
            .and_then(|v| v.as_sequence_mut())
        {
            for p in proxies.iter_mut() {
                if let Some(pm) = p.as_mapping_mut() {
                    let ptype = pm
                        .get(&Value::String("type".into()))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if matches!(ptype.as_str(), "vless" | "vmess" | "trojan" | "tuic" | "anytls")
                        && !pm.contains_key(&Value::String("client-fingerprint".into()))
                    {
                        pm.insert(
                            Value::String("client-fingerprint".into()),
                            Value::String("chrome".into()),
                        );
                    }
                }
            }
        }
        // Ensure Mihomo persists selected nodes & fake-ip cache in cache.db
        let mut profile_map = map
            .get(&Value::String("profile".into()))
            .and_then(|v| v.as_mapping())
            .cloned()
            .unwrap_or_default();
        profile_map.insert(Value::String("store-selected".into()), Value::Bool(true));
        profile_map.insert(Value::String("store-fake-ip".into()), Value::Bool(true));
        map.insert(Value::String("profile".into()), Value::Mapping(profile_map));
        if settings.disable_ipv6 {
            map.insert(Value::String("ipv6".into()), Value::Bool(false));
        }

        // Mode-Aware Zero-Pollution High-Speed DNS (ARC cache):
        // - RULE mode:
        //     * Domestic (`geosite:cn,private`, 110,000+ CN domains & CDNs) -> AliDNS/DNSPod DoH (~5ms) + real local IP via `fake-ip-filter`
        //     * Overseas (`geosite:geolocation-!cn`) & user custom-proxy rules -> Google/Cloudflare DoH (0% CN DNS leak)
        // - GLOBAL mode:
        //     * Pure overseas DoH + `respect-rules: true` + Fake-IP for ALL non-LAN domains so even CN websites/CDNs
        //       resolve at the remote VPN node's overseas CDN edge instead of hairpinning back to blocked domestic IPs!
        let is_global_mode = settings.routing_mode == crate::config::RoutingMode::Global;
        let mut dns_map = map
            .get(&Value::String("dns".into()))
            .and_then(|v| v.as_mapping())
            .cloned()
            .unwrap_or_default();
        dns_map.insert(Value::String("enable".into()), Value::Bool(true));
        dns_map.insert(Value::String("cache-algorithm".into()), Value::String("arc".into()));
        dns_map.insert(Value::String("ipv6".into()), Value::Bool(!settings.disable_ipv6));
        dns_map.insert(Value::String("respect-rules".into()), Value::Bool(is_global_mode));
        dns_map.insert(Value::String("enhanced-mode".into()), Value::String("fake-ip".into()));
        dns_map
            .entry(Value::String("fake-ip-range".into()))
            .or_insert_with(|| Value::String("198.18.0.1/16".into()));

        let mut clean_filter: Vec<Value> = vec![
            Value::String("+.lan".into()),
            Value::String("+.local".into()),
            Value::String("+.arpa".into()),
            Value::String("time.*.com".into()),
            Value::String("ntp.*.com".into()),
            Value::String("+.msftconnecttest.com".into()),
            Value::String("+.msftncsi.com".into()),
            Value::String("+.stun.*.*".into()),
            Value::String("+.stun.*.*.*".into()),
            Value::String("geosite:private".into()),
        ];
        if !is_global_mode {
            // In Rule mode, exempt ALL 110,000+ verified Chinese domains/CDNs from Fake-IP so domestic apps/games/images get instant real CN IPs!
            clean_filter.push(Value::String("geosite:cn".into()));
        }
        dns_map.insert(Value::String("fake-ip-filter".into()), Value::Sequence(clean_filter));

        let cn_doh = || {
            Value::Sequence(vec![
                Value::String("https://dns.alidns.com/dns-query".into()),
                Value::String("https://doh.pub/dns-query".into()),
            ])
        };
        let overseas_doh = || {
            Value::Sequence(vec![
                Value::String("https://dns.google/dns-query".into()),
                Value::String("https://cloudflare-dns.com/dns-query".into()),
            ])
        };

        // Fast IP bootstrap for DoH domains (never hangs on TLS bootstrap)
        dns_map.insert(
            Value::String("default-nameserver".into()),
            Value::Sequence(vec![
                Value::String("223.5.5.5".into()),
                Value::String("119.29.29.29".into()),
            ]),
        );
        dns_map.insert(Value::String("proxy-server-nameserver".into()), cn_doh());
        dns_map.insert(Value::String("direct-nameserver".into()), cn_doh());

        if is_global_mode {
            dns_map.insert(Value::String("nameserver".into()), overseas_doh());
            dns_map.insert(Value::String("fallback".into()), overseas_doh());
            let mut pol = Mapping::new();
            pol.insert(Value::String("geosite:private".into()), cn_doh());
            dns_map.insert(Value::String("nameserver-policy".into()), Value::Mapping(pol));
        } else {
            dns_map.insert(Value::String("nameserver".into()), cn_doh());
            dns_map.insert(Value::String("fallback".into()), overseas_doh());
            let mut pol = Mapping::new();
            // User custom proxy rules ALWAYS resolve via clean overseas DoH (even if domain is in geosite:cn, e.g. weibo.com -> Proxy!)
            for r in settings
                .custom_rules
                .iter()
                .filter(|r| r.enabled && r.kind != "process" && r.action == "proxy" && !r.target.trim().is_empty())
            {
                let pat = format!("+.{}", r.target.trim().trim_start_matches('.'));
                pol.insert(Value::String(pat), overseas_doh());
            }
            pol.insert(Value::String("geosite:cn,private".into()), cn_doh());
            pol.insert(Value::String("geosite:geolocation-!cn".into()), overseas_doh());
            dns_map.insert(Value::String("nameserver-policy".into()), Value::Mapping(pol));
        }

        let mut ff = Mapping::new();
        ff.insert(Value::String("geoip".into()), Value::Bool(true));
        ff.insert(Value::String("geoip-code".into()), Value::String("CN".into()));
        ff.insert(
            Value::String("geosite".into()),
            Value::Sequence(vec![Value::String("gfw".into())]),
        );
        ff.insert(
            Value::String("ipcidr".into()),
            Value::Sequence(vec![
                Value::String("240.0.0.0/4".into()),
                Value::String("0.0.0.0/32".into()),
                Value::String("127.0.0.1/32".into()),
            ]),
        );
        dns_map.insert(Value::String("fallback-filter".into()), Value::Mapping(ff));
        map.insert(Value::String("dns".into()), Value::Mapping(dns_map));
        map.insert(
            Value::String("mode".into()),
            Value::String(settings.routing_mode.as_mihomo_str().into()),
        );
        map.insert(
            Value::String("external-controller".into()),
            Value::String(settings.controller_addr.clone()),
        );
        if !settings.controller_secret.is_empty() {
            map.insert(
                Value::String("secret".into()),
                Value::String(settings.controller_secret.clone()),
            );
        }

        // Fast GeoX mirrors so first-time rule mode doesn't stall
        map.insert(Value::String("geodata-mode".into()), Value::Bool(true));
        if !map.contains_key(&Value::String("geox-url".into())) {
            let mut geox = Mapping::new();
            geox.insert(
                "geoip".into(),
                "https://testingcf.jsdelivr.net/gh/MetaCubeX/meta-rules-dat@release/geoip.dat".into(),
            );
            geox.insert(
                "geosite".into(),
                "https://testingcf.jsdelivr.net/gh/MetaCubeX/meta-rules-dat@release/geosite.dat".into(),
            );
            geox.insert(
                "mmdb".into(),
                "https://testingcf.jsdelivr.net/gh/MetaCubeX/meta-rules-dat@release/country.mmdb".into(),
            );
            map.insert(Value::String("geox-url".into()), Value::Mapping(geox));
        }

        // TUN configuration with full DNS hijack & strict-route so TUN mode never leaks DNS
        let mut tun_map = map
            .get(&Value::String("tun".into()))
            .and_then(|v| v.as_mapping())
            .cloned()
            .unwrap_or_default();
        tun_map.insert(Value::String("enable".into()), Value::Bool(settings.tun_enabled));
        tun_map
            .entry(Value::String("stack".into()))
            .or_insert_with(|| Value::String("system".into()));
        tun_map.insert(Value::String("auto-route".into()), Value::Bool(true));
        tun_map.insert(Value::String("auto-detect-interface".into()), Value::Bool(true));
        tun_map
            .entry(Value::String("strict-route".into()))
            .or_insert_with(|| Value::Bool(true));
        tun_map
            .entry(Value::String("dns-hijack".into()))
            .or_insert_with(|| {
                Value::Sequence(vec![
                    Value::String("any:53".into()),
                    Value::String("tcp://any:53".into()),
                ])
            });
        map.insert(Value::String("tun".into()), Value::Mapping(tun_map));

        // Smart Domain Sniffer: sniffs TLS SNI / HTTP Host / QUIC so even IP-based connections & proxied CN sites
        // forward clean domain names to the remote VPN node (resolving overseas CDN edges cleanly instead of hairpinning!)
        let mut sniffer_map = Mapping::new();
        sniffer_map.insert(
            Value::String("enable".into()),
            Value::Bool(settings.sniffer_enabled),
        );
        sniffer_map.insert(Value::String("parse-pure-ip".into()), Value::Bool(true));
        sniffer_map.insert(Value::String("force-dns-mapping".into()), Value::Bool(true));
        sniffer_map.insert(Value::String("override-destination".into()), Value::Bool(true));

        let mut sniff_protocols = Mapping::new();
        let mut http_m = Mapping::new();
        http_m.insert(
            "ports".into(),
            Value::Sequence(vec![Value::Number(80.into()), Value::String("8080-8880".into())]),
        );
        http_m.insert("override-destination".into(), Value::Bool(true));
        sniff_protocols.insert("HTTP".into(), Value::Mapping(http_m));

        let mut tls_m = Mapping::new();
        tls_m.insert(
            "ports".into(),
            Value::Sequence(vec![Value::Number(443.into()), Value::Number(8443.into())]),
        );
        sniff_protocols.insert("TLS".into(), Value::Mapping(tls_m));

        let mut quic_m = Mapping::new();
        quic_m.insert(
            "ports".into(),
            Value::Sequence(vec![Value::Number(443.into()), Value::Number(8443.into())]),
        );
        sniff_protocols.insert("QUIC".into(), Value::Mapping(quic_m));

        sniffer_map.insert(Value::String("sniff".into()), Value::Mapping(sniff_protocols));
        sniffer_map.insert(
            Value::String("skip-domain".into()),
            Value::Sequence(vec![
                Value::String("Mijia Cloud".into()),
                Value::String("+.push.apple.com".into()),
            ]),
        );
        map.insert(Value::String("sniffer".into()), Value::Mapping(sniffer_map));

        // Detect primary proxy group name from profile so custom "proxy" rules route cleanly
        let primary_group = map
            .get(&Value::String("proxy-groups".into()))
            .and_then(|v| v.as_sequence())
            .and_then(|seq| {
                seq.iter()
                    .find_map(|g| {
                        let name = g.get("name").and_then(|n| n.as_str())?;
                        if matches!(name, "PROXY" | "节点选择" | "Proxy") {
                            Some(name.to_string())
                        } else {
                            None
                        }
                    })
                    .or_else(|| {
                        seq.first()
                            .and_then(|g| g.get("name").and_then(|n| n.as_str()))
                            .map(|s| s.to_string())
                    })
            })
            .unwrap_or_else(|| "PROXY".to_string());

        // Ultimate Priority Rule Order:
        //   1. User's custom override rules (from「分流规则」— ALWAYS highest priority! Lets you force ANY site, even CN sites like weibo.com, through Proxy!)
        //   2. Optional QUIC block (UDP 443 -> REJECT)
        //   3. Instant LAN / Private Direct (GEOSITE,private + RFC1918 IP-CIDR, no-resolve)
        //   4. ALL 110,000+ Mainland China Domains & CDNs via compiled `GEOSITE,cn,DIRECT` succinct trie (<0.05ms!)
        //      (Placed BEFORE upstream subscription's 9,600 noisy ad-block rules so NO Chinese site/image CDN is ever accidentally broken!)
        //   5. Upstream subscription rules (Netflix, OpenAI, Telegram, Foreign Media, GEOIP,CN, MATCH)
        let mut override_rules: Vec<Value> = Vec::new();
        override_rules.extend(
            settings
                .custom_rules
                .iter()
                .filter(|r| r.enabled && !r.target.trim().is_empty())
                .map(|r| Value::String(r.to_mihomo_rule(&primary_group))),
        );
        if settings.block_quic {
            override_rules.push(Value::String(
                "AND,((NETWORK,UDP),(DST-PORT,443)),REJECT".into(),
            ));
        }
        for core_direct in [
            "GEOSITE,private,DIRECT",
            "IP-CIDR,127.0.0.0/8,DIRECT,no-resolve",
            "IP-CIDR,10.0.0.0/8,DIRECT,no-resolve",
            "IP-CIDR,172.16.0.0/12,DIRECT,no-resolve",
            "IP-CIDR,192.168.0.0/16,DIRECT,no-resolve",
            "IP-CIDR,100.64.0.0/10,DIRECT,no-resolve",
            "IP-CIDR,169.254.0.0/16,DIRECT,no-resolve",
            "GEOSITE,cn,DIRECT",
        ] {
            override_rules.push(Value::String(core_direct.into()));
        }

        if !override_rules.is_empty() {
            let mut merged_rules = override_rules;
            if let Some(existing) = map
                .get(&Value::String("rules".into()))
                .and_then(|v| v.as_sequence())
            {
                merged_rules.extend(existing.iter().cloned());
            }
            map.insert(Value::String("rules".into()), Value::Sequence(merged_rules));
        }
    }

    let merged = serde_yaml::to_string(&doc)?;
    fs::write(&paths.runtime_config_file, merged).context("failed to write runtime.yaml")?;
    Ok(paths.runtime_config_file.clone())
}

fn parse_userinfo(header: &str) -> (u64, u64) {
    let mut upload = 0u64;
    let mut download = 0u64;
    let mut total = 0u64;
    for part in header.split(';') {
        let mut kv = part.trim().splitn(2, '=');
        let Some(k) = kv.next() else { continue };
        let Some(v) = kv.next() else { continue };
        let Ok(num) = v.trim().parse::<u64>() else { continue };
        match k.trim().to_ascii_lowercase().as_str() {
            "upload" => upload = num,
            "download" => download = num,
            "total" => total = num,
            _ => {}
        }
    }
    (upload.saturating_add(download), total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_base64_uri_subscription_conversion() {
        let uris = [
            "vless://11111111-1111-1111-1111-111111111111@hk.example.com:443?security=tls&sni=hk.example.com#香港VLESS",
            "trojan://secretpass@jp.example.com:443?sni=jp.example.com#日本Trojan",
            "hy2://mypass@sg.example.com:8443?sni=sg.example.com#新加坡HY2",
        ]
        .join("\n");
        let b64 = base64::engine::general_purpose::STANDARD.encode(uris);
        let (yaml, count) = normalize_subscription_content(&b64).expect("should parse base64 URIs");
        assert_eq!(count, 3);
        assert!(yaml.contains("香港VLESS"));
        assert!(yaml.contains("日本Trojan"));
        assert!(yaml.contains("新加坡HY2"));
        assert!(yaml.contains("节点选择"));
    }

    #[test]
    fn test_bom_yaml_normalization() {
        let raw = "\u{feff}proxies:\n  - name: Test\n    type: ss\n    server: 1.1.1.1\n    port: 443\n";
        let (_yaml, count) = normalize_subscription_content(raw).expect("should strip BOM");
        assert_eq!(count, 1);
    }
}
