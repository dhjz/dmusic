//! 在线升级：拉取 GitHub Release 的 `latest.json`、流式下载 ZIP、纯 Rust 解压校验、
//! 拉起无窗口 PowerShell 覆盖程序文件并重启。

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};

use crate::config::exe_dir;

pub const LATEST_JSON_URL: &str =
    "https://github.com/dhjz/dmusic/releases/latest/download/latest.json";

pub const MIRROR_PRESETS: &[(&str, &str)] = &[
    ("https://x.199311.xyz/", "x.199311.xyz (默认)"),
    ("https://proxy.vvvv.ee/", "proxy.vvvv.ee"),
    ("https://gh-proxy.org/", "gh-proxy.org"),
    ("https://cdn.gh-proxy.org/", "cdn.gh-proxy.org"),
    ("", "直连 GitHub"),
];

pub const fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub const fn channel_key() -> &'static str {
    "standard"
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PackageInfo {
    pub name: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LatestManifest {
    pub version: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub packages: BTreeMap<String, PackageInfo>,
}

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub notes: String,
    pub package_name: String,
    pub download_url: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub enum CheckResult {
    UpToDate { current: String },
    Available(UpdateInfo),
}

#[derive(Debug, Clone)]
pub enum UpdateProgress {
    Checking,
    CheckDone(Result<CheckResult, String>),
    Downloading { downloaded: u64, total: u64 },
    Extracting,
    ReadyToApply(PathBuf),
    Error(String),
}

pub fn build_github_url(mirror: &str, github_url: &str) -> String {
    let m = mirror.trim();
    if m.is_empty() {
        return github_url.to_string();
    }
    let normalized = format!("{}/", m.trim_end_matches('/'));
    if github_url.starts_with(&normalized) {
        return github_url.to_string();
    }
    format!("{normalized}{}", github_url.trim_start_matches('/'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Semver {
    major: u64,
    minor: u64,
    patch: u64,
    pre: bool,
}

fn parse_semver(raw: &str) -> Option<Semver> {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match s.split_once('-') {
        Some((c, _)) => (c, true),
        None => (s.split_once('+').map_or(s, |(c, _)| c), false),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Semver {
        major,
        minor,
        patch,
        pre,
    })
}

pub fn compare_semver(a: &str, b: &str) -> Ordering {
    match (parse_semver(a), parse_semver(b)) {
        (Some(va), Some(vb)) => {
            (va.major, va.minor, va.patch, !va.pre).cmp(&(vb.major, vb.minor, vb.patch, !vb.pre))
        }
        _ => a.trim().cmp(b.trim()),
    }
}

fn make_agent(timeout_secs: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(timeout_secs)))
        .user_agent(format!("DMusic/{}", current_version()))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

pub fn spawn_check(
    mirror: String,
    tx: Sender<UpdateProgress>,
    wake: Option<Box<dyn Fn() + Send + Sync>>,
) {
    std::thread::spawn(move || {
        let notify = |msg: UpdateProgress| {
            let _ = tx.send(msg);
            if let Some(w) = &wake {
                w();
            }
        };
        notify(UpdateProgress::Checking);
        let res = check_update(&mirror);
        notify(UpdateProgress::CheckDone(res));
    });
}

pub fn check_update(mirror: &str) -> Result<CheckResult, String> {
    let url = build_github_url(mirror, LATEST_JSON_URL);
    let agent = make_agent(30);
    let mut resp = agent
        .get(&url)
        .call()
        .map_err(|e| format!("检查更新失败：{e}"))?;
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("读取更新清单失败：{e}"))?;
    let manifest: LatestManifest =
        serde_json::from_str(&text).map_err(|e| format!("latest.json 格式错误：{e}"))?;

    let current = current_version().to_string();
    if compare_semver(&manifest.version, &current) != Ordering::Greater {
        return Ok(CheckResult::UpToDate { current });
    }

    let key = channel_key();
    let pkg = manifest
        .packages
        .get(key)
        .ok_or_else(|| format!("更新清单中缺少 {key} 版本包"))?;
    if pkg.name.trim().is_empty() {
        return Err("更新清单中包名为空".into());
    }
    let raw_url = if pkg.url.trim().is_empty() {
        format!(
            "https://github.com/dhjz/dmusic/releases/latest/download/{}",
            pkg.name.trim()
        )
    } else {
        pkg.url.trim().to_string()
    };
    let download_url = build_github_url(mirror, &raw_url);
    Ok(CheckResult::Available(UpdateInfo {
        current,
        latest: manifest.version,
        notes: manifest.notes,
        package_name: pkg.name.clone(),
        download_url,
        size: pkg.size,
    }))
}

pub fn spawn_download_and_extract(
    info: UpdateInfo,
    tx: Sender<UpdateProgress>,
    wake: Option<Box<dyn Fn() + Send + Sync>>,
) {
    std::thread::spawn(move || {
        let notify = |msg: UpdateProgress| {
            let _ = tx.send(msg);
            if let Some(w) = &wake {
                w();
            }
        };
        match download_and_extract(&info, &notify) {
            Ok(staging) => notify(UpdateProgress::ReadyToApply(staging)),
            Err(e) => notify(UpdateProgress::Error(e)),
        }
    });
}

fn update_dir() -> PathBuf {
    crate::config::data_dir().join("update")
}

fn download_and_extract(
    info: &UpdateInfo,
    notify: &dyn Fn(UpdateProgress),
) -> Result<PathBuf, String> {
    let dir = update_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建更新目录失败：{e}"))?;
    let zip_path = dir.join("update_download.zip");
    let staging_dir = dir.join("staging");

    notify(UpdateProgress::Downloading {
        downloaded: 0,
        total: info.size,
    });

    let agent = make_agent(180);
    let mut resp = agent
        .get(&info.download_url)
        .call()
        .map_err(|e| format!("下载更新包失败：{e}"))?;

    let header_len = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let total = if header_len > 0 { header_len } else { info.size };

    {
        let mut out =
            fs::File::create(&zip_path).map_err(|e| format!("创建临时压缩包失败：{e}"))?;
        let mut reader = resp.body_mut().as_reader();
        let mut buf = [0u8; 32 * 1024];
        let mut downloaded = 0u64;
        let mut last_tick = Instant::now();
        loop {
            let n = reader.read(&mut buf).map_err(|e| format!("下载中断：{e}"))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("写入临时文件失败：{e}"))?;
            downloaded += n as u64;
            if last_tick.elapsed() >= Duration::from_millis(80) {
                last_tick = Instant::now();
                notify(UpdateProgress::Downloading { downloaded, total });
            }
        }
        out.flush().map_err(|e| format!("刷新写入失败：{e}"))?;
        notify(UpdateProgress::Downloading { downloaded, total });

        if info.size > 0 && downloaded != info.size {
            let _ = fs::remove_file(&zip_path);
            return Err(format!(
                "文件大小校验失败：期望 {} 字节，实际 {} 字节",
                info.size, downloaded
            ));
        }
    }

    notify(UpdateProgress::Extracting);
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir_all(&staging_dir).map_err(|e| format!("创建解压目录失败：{e}"))?;

    let zip_bytes = fs::read(&zip_path).map_err(|e| format!("读取压缩包失败：{e}"))?;
    extract_zip(&zip_bytes, &staging_dir)?;
    if !staging_dir.join("DMusic.exe").is_file() {
        return Err("更新包校验失败：压缩包中未找到 DMusic.exe".into());
    }
    Ok(staging_dir)
}

fn read_u16_le(b: &[u8], off: usize) -> Result<u16, String> {
    let slice = b.get(off..off + 2).ok_or("ZIP 数据意外截断")?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(b: &[u8], off: usize) -> Result<u32, String> {
    let slice = b.get(off..off + 4).ok_or("ZIP 数据意外截断")?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn sanitize_zip_entry_path(raw: &str) -> Result<(PathBuf, bool), String> {
    let normalized = raw.replace('\\', "/");
    let is_dir = normalized.ends_with('/');
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok((PathBuf::new(), true));
    }
    if trimmed.contains('\0') || trimmed.starts_with('/') || trimmed.contains(':') {
        return Err(format!("非法 ZIP 条目路径：{raw}"));
    }
    let mut rel = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(p) => rel.push(p),
            Component::CurDir => {}
            _ => return Err(format!("非法 ZIP 条目路径：{raw}")),
        }
    }
    if rel.as_os_str().is_empty() && !is_dir {
        return Err(format!("非法 ZIP 条目路径：{raw}"));
    }
    Ok((rel, is_dir))
}

pub fn extract_zip(data: &[u8], dest_dir: &Path) -> Result<Vec<PathBuf>, String> {
    if data.len() < 22 {
        return Err("ZIP 文件过小或损坏".into());
    }
    let min_off = data.len().saturating_sub(22 + 65535);
    let mut eocd_off = None;
    for pos in (min_off..=data.len() - 22).rev() {
        if read_u32_le(data, pos)? == 0x0605_4b50 {
            let comment_len = read_u16_le(data, pos + 20)? as usize;
            if pos + 22 + comment_len == data.len() {
                eocd_off = Some(pos);
                break;
            }
        }
    }
    let eocd = eocd_off.ok_or("未找到 ZIP 中央目录结束标记")?;
    let total_entries = read_u16_le(data, eocd + 10)? as usize;
    let cd_size = read_u32_le(data, eocd + 12)? as usize;
    let cd_offset = read_u32_le(data, eocd + 16)? as usize;
    if cd_offset.saturating_add(cd_size) > eocd {
        return Err("ZIP 中央目录范围无效".into());
    }

    let mut extracted = Vec::new();
    let mut cursor = cd_offset;
    for _ in 0..total_entries {
        if cursor + 46 > cd_offset + cd_size {
            return Err("ZIP 中央目录条目损坏".into());
        }
        if read_u32_le(data, cursor)? != 0x0201_4b50 {
            return Err("ZIP 中央目录签名无效".into());
        }
        let method = read_u16_le(data, cursor + 10)?;
        let crc32 = read_u32_le(data, cursor + 16)?;
        let comp_size = read_u32_le(data, cursor + 20)?;
        let uncomp_size = read_u32_le(data, cursor + 24)?;
        let name_len = read_u16_le(data, cursor + 28)? as usize;
        let extra_len = read_u16_le(data, cursor + 30)? as usize;
        let comment_len = read_u16_le(data, cursor + 32)? as usize;
        let local_offset = read_u32_le(data, cursor + 42)?;

        if comp_size == u32::MAX || uncomp_size == u32::MAX || local_offset == u32::MAX {
            return Err("不支持 ZIP64 格式".into());
        }
        let name_end = cursor + 46 + name_len;
        let name_bytes = data.get(cursor + 46..name_end).ok_or("ZIP 文件名越界")?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        cursor = name_end + extra_len + comment_len;

        let (rel, is_dir) = sanitize_zip_entry_path(&name)?;
        if is_dir {
            if !rel.as_os_str().is_empty() {
                fs::create_dir_all(dest_dir.join(&rel))
                    .map_err(|e| format!("创建目录失败：{e}"))?;
            }
            continue;
        }

        let lf = local_offset as usize;
        if read_u32_le(data, lf)? != 0x0403_4b50 {
            return Err(format!("ZIP 本地文件头无效：{name}"));
        }
        let lf_name_len = read_u16_le(data, lf + 26)? as usize;
        let lf_extra_len = read_u16_le(data, lf + 28)? as usize;
        let data_start = lf + 30 + lf_name_len + lf_extra_len;
        let data_end = data_start.saturating_add(comp_size as usize);
        let compressed = data
            .get(data_start..data_end)
            .ok_or_else(|| format!("ZIP 条目数据越界：{name}"))?;

        let plain = match method {
            0 => compressed.to_vec(),
            8 => {
                let mut dec = DeflateDecoder::new(compressed);
                let mut out = Vec::with_capacity(uncomp_size as usize);
                dec.read_to_end(&mut out)
                    .map_err(|e| format!("解压条目 {name} 失败：{e}"))?;
                out
            }
            other => return Err(format!("不支持的 ZIP 压缩算法 ({other})：{name}")),
        };

        if plain.len() != uncomp_size as usize {
            return Err(format!("解压大小不匹配：{name}"));
        }
        if crc32fast::hash(&plain) != crc32 {
            return Err(format!("CRC32 校验失败：{name}"));
        }

        let out_path = dest_dir.join(&rel);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建父目录失败：{e}"))?;
        }
        fs::write(&out_path, &plain)
            .map_err(|e| format!("写出文件 {} 失败：{e}", rel.display()))?;
        extracted.push(out_path);
    }

    Ok(extracted)
}

/// 本地已存在的用户配置不应被更新包里的文件覆盖（配置位于 `data/` 目录下）。
fn preserve_local_configs(staging_dir: &Path, target_dir: &Path) -> Result<Vec<&'static str>, String> {
    const PRESERVED: &[&str] = &[
        "data/config.json",
        "data/list.json.gz",
        "data/cache.json.gz",
        "data/list.json",
        "data/cache.json",
    ];
    let mut kept = Vec::new();
    for rel in PRESERVED {
        if !target_dir.join(rel).is_file() {
            continue;
        }
        let staged = staging_dir.join(rel);
        if staged.exists() {
            fs::remove_file(&staged).map_err(|e| format!("保留本地配置 {rel} 失败：{e}"))?;
            kept.push(*rel);
        }
    }
    Ok(kept)
}

#[cfg(windows)]
pub fn launch_apply_and_restart(staging_dir: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let current_exe =
        std::env::current_exe().map_err(|e| format!("获取当前程序路径失败：{e}"))?;
    let target_dir = exe_dir();
    let _ = preserve_local_configs(staging_dir, &target_dir)?;
    let dir = update_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建更新目录失败：{e}"))?;
    let zip_path = dir.join("update_download.zip");
    let script_path = dir.join("apply_update.ps1");
    let pid = std::process::id();

    let ps_quote = |p: &Path| p.to_string_lossy().replace('\'', "''");
    let script = format!(
        "\u{FEFF}$ErrorActionPreference = 'Stop'\r\n\
         $pidToWait = {pid}\r\n\
         $staging = '{staging}'\r\n\
         $target = '{target}'\r\n\
         $exe = '{exe}'\r\n\
         $zip = '{zip}'\r\n\
         $self = $MyInvocation.MyCommand.Path\r\n\
         try {{ Wait-Process -Id $pidToWait -Timeout 20 -ErrorAction SilentlyContinue }} catch {{}}\r\n\
         Start-Sleep -Milliseconds 300\r\n\
         for ($i = 0; $i -lt 24; $i++) {{\r\n\
             try {{\r\n\
                 Copy-Item -Path (Join-Path $staging '*') -Destination $target -Recurse -Force\r\n\
                 break\r\n\
             }} catch {{\r\n\
                 if ($i -eq 23) {{ throw }}\r\n\
                 Start-Sleep -Milliseconds 250\r\n\
             }}\r\n\
         }}\r\n\
         Start-Process -FilePath $exe -WorkingDirectory $target\r\n\
         Remove-Item -Path $staging -Recurse -Force -ErrorAction SilentlyContinue\r\n\
         Remove-Item -Path $zip -Force -ErrorAction SilentlyContinue\r\n\
         Remove-Item -Path $self -Force -ErrorAction SilentlyContinue\r\n",
        pid = pid,
        staging = ps_quote(staging_dir),
        target = ps_quote(&target_dir),
        exe = ps_quote(&current_exe),
        zip = ps_quote(&zip_path),
    );

    fs::write(&script_path, script.as_bytes()).map_err(|e| format!("写入更新脚本失败：{e}"))?;

    std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script_path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("启动更新脚本失败：{e}"))?;

    Ok(())
}

#[cfg(not(windows))]
pub fn launch_apply_and_restart(_staging_dir: &Path) -> Result<(), String> {
    Err("仅支持在 Windows 上自动覆盖更新".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::DeflateEncoder;

    #[test]
    fn build_github_url_handles_mirror_formats() {
        assert_eq!(build_github_url("", LATEST_JSON_URL), LATEST_JSON_URL);
        assert_eq!(
            build_github_url("https://x.199311.xyz", LATEST_JSON_URL),
            format!("https://x.199311.xyz/{LATEST_JSON_URL}")
        );
        assert_eq!(
            build_github_url("https://x.199311.xyz/", LATEST_JSON_URL),
            format!("https://x.199311.xyz/{LATEST_JSON_URL}")
        );
    }

    #[test]
    fn semver_comparison_handles_multi_digit_and_prefix() {
        assert_eq!(compare_semver("1.0.10", "1.0.2"), Ordering::Greater);
        assert_eq!(compare_semver("v1.0.3", "1.0.2"), Ordering::Greater);
        assert_eq!(compare_semver("v1.0.2", "1.0.2"), Ordering::Equal);
        assert_eq!(compare_semver("1.0.2-rc1", "1.0.2"), Ordering::Less);
        assert_eq!(compare_semver("1.1.0", "1.0.99"), Ordering::Greater);
    }

    #[test]
    fn extract_zip_supports_stored_and_deflate_and_rejects_traversal() {
        fn build_test_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
            let mut out = Vec::new();
            let mut cd = Vec::new();
            for &(name, body, deflate) in entries {
                let offset = out.len() as u32;
                let crc = crc32fast::hash(body);
                let (method, comp) = if deflate {
                    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                    enc.write_all(body).unwrap();
                    (8u16, enc.finish().unwrap())
                } else {
                    (0u16, body.to_vec())
                };
                out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
                out.extend_from_slice(&20u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&method.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&crc.to_le_bytes());
                out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
                out.extend_from_slice(&(body.len() as u32).to_le_bytes());
                out.extend_from_slice(&(name.len() as u16).to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(name.as_bytes());
                out.extend_from_slice(&comp);

                cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
                cd.extend_from_slice(&20u16.to_le_bytes());
                cd.extend_from_slice(&20u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&method.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&crc.to_le_bytes());
                cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
                cd.extend_from_slice(&(body.len() as u32).to_le_bytes());
                cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u32.to_le_bytes());
                cd.extend_from_slice(&offset.to_le_bytes());
                cd.extend_from_slice(name.as_bytes());
            }
            let cd_off = out.len() as u32;
            let cd_len = cd.len() as u32;
            out.extend_from_slice(&cd);
            out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            out.extend_from_slice(&cd_len.to_le_bytes());
            out.extend_from_slice(&cd_off.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out
        }

        let temp = std::env::temp_dir().join(format!("dm_zip_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir_all(&temp).unwrap();

        let zip = build_test_zip(&[
            ("DMusic.exe", b"MZ_FAKE_EXE_CONTENT_12345", true),
            ("config.json", b"{\"volume\":0.8}", false),
        ]);
        let files = extract_zip(&zip, &temp).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(
            fs::read(temp.join("DMusic.exe")).unwrap(),
            b"MZ_FAKE_EXE_CONTENT_12345"
        );
        assert_eq!(
            fs::read(temp.join("config.json")).unwrap(),
            b"{\"volume\":0.8}"
        );

        let bad_zip = build_test_zip(&[("../evil.exe", b"bad", false)]);
        assert!(extract_zip(&bad_zip, &temp).is_err());

        let _ = fs::remove_dir_all(&temp);
    }

    #[test]
    fn preserve_local_configs_keeps_existing() {
        let temp = std::env::temp_dir().join(format!("dm_preserve_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp);
        let staging = temp.join("staging");
        let target = temp.join("target");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(staging.join("data")).unwrap();
        fs::create_dir_all(target.join("data")).unwrap();
        fs::write(staging.join("DMusic.exe"), b"new exe").unwrap();
        fs::write(staging.join("data/config.json"), b"new json").unwrap();
        fs::write(target.join("data/config.json"), b"local json").unwrap();

        let kept = preserve_local_configs(&staging, &target).unwrap();
        assert_eq!(kept, vec!["data/config.json"]);
        assert!(!staging.join("data/config.json").exists());
        assert!(staging.join("DMusic.exe").exists());
        assert_eq!(fs::read(target.join("data/config.json")).unwrap(), b"local json");

        let _ = fs::remove_dir_all(&temp);
    }
}
