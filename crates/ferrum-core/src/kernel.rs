use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

/// Download the latest official Mihomo kernel for the current platform (Windows x64 / macOS arm64 & x64)
/// and extract it to `<dest_dir>/mihomo[.exe]`.
pub async fn download_latest_mihomo(dest_dir: &Path) -> Result<(PathBuf, String)> {
    let client = reqwest::Client::builder()
        .user_agent("XChain/1.0.0")
        .timeout(std::time::Duration::from_secs(90))
        .build()?;

    let release: GithubRelease = client
        .get("https://api.github.com/repos/MetaCubeX/mihomo/releases/latest")
        .send()
        .await
        .context("无法连接 GitHub Releases API（请检查网络）")?
        .error_for_status()
        .context("GitHub API 返回错误")?
        .json()
        .await
        .context("解析 Mihomo 版本信息失败")?;

    let asset = if cfg!(windows) {
        release
            .assets
            .iter()
            .find(|a| {
                let n = a.name.to_ascii_lowercase();
                n.contains("windows-amd64-compatible") && n.ends_with(".zip") && !n.contains("go120")
            })
            .or_else(|| {
                release.assets.iter().find(|a| {
                    let n = a.name.to_ascii_lowercase();
                    n.starts_with("mihomo-windows-amd64-v") && n.ends_with(".zip") && !n.contains("go120")
                })
            })
            .or_else(|| {
                release.assets.iter().find(|a| {
                    let n = a.name.to_ascii_lowercase();
                    n.contains("windows-amd64") && n.ends_with(".zip")
                })
            })
            .ok_or_else(|| anyhow!("未找到适配的 Windows amd64 Mihomo 安装包"))?
    } else if cfg!(target_os = "macos") {
        let arch_key = if cfg!(target_arch = "aarch64") {
            "darwin-arm64"
        } else {
            "darwin-amd64"
        };
        release
            .assets
            .iter()
            .find(|a| {
                let n = a.name.to_ascii_lowercase();
                n.contains(arch_key) && n.ends_with(".gz") && !n.contains("go120") && !n.contains("compatible")
            })
            .or_else(|| {
                release.assets.iter().find(|a| {
                    let n = a.name.to_ascii_lowercase();
                    n.contains(arch_key) && n.ends_with(".gz")
                })
            })
            .ok_or_else(|| anyhow!("未找到适配的 macOS ({arch_key}) Mihomo 安装包"))?
    } else {
        return Err(anyhow!("当前平台暂不支持自动下载 Mihomo"));
    };

    let bytes = client
        .get(&asset.browser_download_url)
        .send()
        .await
        .context("下载 Mihomo 压缩包失败")?
        .error_for_status()
        .context("Mihomo 下载链接返回错误")?
        .bytes()
        .await
        .context("读取 Mihomo 压缩包数据失败")?;

    fs::create_dir_all(dest_dir)?;
    let out_path = dest_dir.join(if cfg!(windows) { "mihomo.exe" } else { "mihomo" });

    if cfg!(windows) {
        let tmp_path = dest_dir.join("mihomo.exe.tmp");
        let reader = Cursor::new(bytes);
        let mut archive = zip::ZipArchive::new(reader).context("解压 Mihomo 压缩包失败")?;
        let mut found = false;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            if entry.name().to_ascii_lowercase().ends_with(".exe") {
                let mut buf = Vec::with_capacity(entry.size() as usize);
                entry.read_to_end(&mut buf)?;
                fs::write(&tmp_path, &buf).context("写入 mihomo.exe 失败")?;
                found = true;
                break;
            }
        }
        if !found {
            return Err(anyhow!("压缩包中未找到 .exe 可执行文件"));
        }
        if out_path.exists() {
            let _ = fs::remove_file(&out_path);
        }
        fs::rename(&tmp_path, &out_path).context("替换 mihomo.exe 失败")?;
    } else {
        let gz_path = dest_dir.join("mihomo.gz");
        let tmp_path = dest_dir.join("mihomo.tmp");
        fs::write(&gz_path, &bytes).context("写入 mihomo.gz 失败")?;
        let out = std::process::Command::new("gunzip")
            .args(["-c", &gz_path.to_string_lossy()])
            .output()
            .context("调用 gunzip 解压失败")?;
        let _ = fs::remove_file(&gz_path);
        if !out.status.success() || out.stdout.is_empty() {
            return Err(anyhow!("解压 macOS Mihomo .gz 失败"));
        }
        fs::write(&tmp_path, &out.stdout).context("写入 mihomo 失败")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755));
        }
        if out_path.exists() {
            let _ = fs::remove_file(&out_path);
        }
        fs::rename(&tmp_path, &out_path).context("替换 mihomo 失败")?;
    }

    Ok((out_path, release.tag_name))
}
