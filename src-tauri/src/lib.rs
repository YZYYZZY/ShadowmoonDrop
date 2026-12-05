/* Shadowmoon Drop · Rust 后端
 *
 * 局域网直传，只用标准库：
 *   发现：UDP 广播（47823），每 2 秒一次；8 秒没心跳就下线。
 *   传输：TCP，先发一行 batch 头（谁发的、有哪些文件、多大），再按顺序发原始字节，
 *         最后一行 {"done":true}。接收端按 batch 表写盘，边收边播进度。
 *
 * 接收目录默认 %USERPROFILE%\Downloads\Shadowmoon Drop。
 */

use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, BufWriter, Read, Write},
    io::{Seek, SeekFrom},
    net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Emitter, Manager, State, Window};
use walkdir::WalkDir;

const DISCOVERY_PORT: u16 = 47823;
const ANNOUNCE_EVERY: Duration = Duration::from_secs(2);
const PEER_TTL: Duration = Duration::from_secs(8);
const IO_BUF: usize = 256 * 1024;
const EVT_PROGRESS: &str = "drop:progress";
const EVT_INCOMING: &str = "drop:incoming";

/* ================= 窗口控制 ================= */

#[tauri::command]
fn win_minimize(window: Window) -> Result<(), String> {
    window.minimize().map_err(|e| e.to_string())
}

#[tauri::command]
fn win_toggle_maximize(window: Window) -> Result<bool, String> {
    let maximized = window.is_maximized().map_err(|e| e.to_string())?;
    if maximized {
        window.unmaximize().map_err(|e| e.to_string())?;
        Ok(false)
    } else {
        window.maximize().map_err(|e| e.to_string())?;
        Ok(true)
    }
}

#[tauri::command]
fn win_close(window: Window) -> Result<(), String> {
    window.close().map_err(|e| e.to_string())
}

/* ================= 共享偏好（与家族其他应用一致） ================= */

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(default)]
struct Prefs {
    theme: String,
    locale: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { theme: "dark".into(), locale: "zh".into() }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(default, rename_all = "camelCase")]
struct DropSettings {
    name: String,
    auto_share: bool,
    auth: bool,
    code: String,
}

impl Default for DropSettings {
    fn default() -> Self {
        Self { name: String::new(), auto_share: false, auth: true, code: String::new() }
    }
}

fn settings_path() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("Shadowmoon").join("drop.json")
}

fn load_settings() -> DropSettings {
    fs::read_to_string(settings_path())
        .ok()
        .and_then(|t| serde_json::from_str::<DropSettings>(t.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_default()
}

fn save_settings(s: &DropSettings) {
    let path = settings_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(s) {
        let _ = fs::write(path, text);
    }
}

/// 四位访问码（1000-9999）。
fn new_code() -> String {
    let seed = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0) as u64;
    let n = 1000 + (seed ^ (seed >> 17) ^ (std::process::id() as u64 * 7919)) % 9000;
    format!("{n}")
}

fn prefs_path() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("Shadowmoon").join("prefs.json")
}

#[tauri::command]
fn prefs_get() -> Option<Prefs> {
    let text = fs::read_to_string(prefs_path()).ok()?;
    serde_json::from_str::<Prefs>(text.trim_start_matches('\u{feff}')).ok()
}

#[tauri::command]
fn prefs_set(prefs: Prefs) -> Result<(), String> {
    let normalized = Prefs {
        theme: match prefs.theme.as_str() {
            "light" | "system" => prefs.theme.clone(),
            _ => "dark".into(),
        },
        locale: if prefs.locale == "en" { "en".into() } else { "zh".into() },
    };
    let path = prefs_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(&normalized).map_err(|e| e.to_string())?;
    fs::write(path, text).map_err(|e| e.to_string())
}

/* ================= 共享状态 ================= */

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SelfInfo {
    id: String,
    name: String,
    port: u16,
    recv_dir: String,
}

#[derive(Clone)]
struct PeerRec {
    name: String,
    ip: String,
    port: u16,
    seen: Instant,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PeerDto {
    id: String,
    name: String,
    addr: String,
    port: u16,
    age_ms: u64,
}

#[derive(Clone)]
struct Share {
    id: String,
    path: PathBuf,
    name: String,
}

#[derive(Clone)]
struct ManualPeer {
    name: String,
    ip: String,
    port: u16,
}

struct Shared {
    id: Mutex<String>,
    name: Mutex<String>,
    port: Mutex<u16>,
    auth: AtomicBool,
    code: Mutex<String>,
    auto_share: AtomicBool,
    peers: Mutex<HashMap<String, PeerRec>>,
    manual: Mutex<Vec<ManualPeer>>,
    recv_dir: Mutex<PathBuf>,
    accept: AtomicBool,
    shares: Mutex<Vec<Share>>,
    share_seq: Mutex<u64>,
    stream_port: Mutex<u16>,
    cancel_send: AtomicBool,
}

impl Shared {
    fn device_name(&self) -> String {
        self.name.lock().map(|g| g.clone()).unwrap_or_else(|_| "Shadowmoon".into())
    }

    fn snapshot(&self) -> DropSettings {
        DropSettings {
            name: self.device_name(),
            auto_share: self.auto_share.load(Ordering::SeqCst),
            auth: self.auth.load(Ordering::SeqCst),
            code: self.code.lock().map(|g| g.clone()).unwrap_or_default(),
        }
    }

    fn new() -> Self {
        let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Shadowmoon".into());
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let id = format!("{:x}-{:x}", std::process::id(), seed);
        let recv = default_recv_dir();
        let _ = fs::create_dir_all(&recv);
        let settings = load_settings();
        let name = if settings.name.trim().is_empty() { host } else { settings.name };
        let code = if settings.code.len() == 4 { settings.code } else { new_code() };
        Self {
            id: Mutex::new(id),
            name: Mutex::new(name),
            port: Mutex::new(0),
            auth: AtomicBool::new(settings.auth),
            code: Mutex::new(code),
            auto_share: AtomicBool::new(settings.auto_share),
            peers: Mutex::new(HashMap::new()),
            manual: Mutex::new(Vec::new()),
            recv_dir: Mutex::new(recv),
            accept: AtomicBool::new(true),
            shares: Mutex::new(Vec::new()),
            share_seq: Mutex::new(0),
            stream_port: Mutex::new(0),
            cancel_send: AtomicBool::new(false),
        }
    }
}

fn default_recv_dir() -> PathBuf {
    let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join("Downloads").join("Shadowmoon Drop")
}

/* ================= 进度上报 ================= */

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    dir: String,
    peer: String,
    done: u64,
    total: u64,
    bytes: u64,
    name: String,
    elapsed_ms: u64,
}

struct Tick<'a> {
    app: Option<&'a AppHandle>,
    dir: &'static str,
    peer: String,
    total: u64,
    done: u64,
    bytes: u64,
    started: Instant,
    last: Mutex<Instant>,
}

impl<'a> Tick<'a> {
    fn new(app: &'a AppHandle, dir: &'static str, peer: String, total: u64) -> Self {
        Tick {
            app: Some(app),
            dir,
            peer,
            total,
            done: 0,
            bytes: 0,
            started: Instant::now(),
            last: Mutex::new(Instant::now() - Duration::from_secs(5)),
        }
    }

    fn emit(&self, name: &str) {
        let Some(app) = self.app else { return };
        let _ = app.emit(
            EVT_PROGRESS,
            Progress {
                dir: self.dir.to_string(),
                peer: self.peer.clone(),
                done: self.done,
                total: self.total,
                bytes: self.bytes,
                name: name.to_string(),
                elapsed_ms: self.started.elapsed().as_millis() as u64,
            },
        );
    }

    fn bump(&mut self, name: &str, n: u64) {
        self.done += 1;
        self.bytes += n;
        self.emit(name);
    }

    /// 传输途中按节流更新（字节数在涨，条目数不变）。
    fn add_bytes(&mut self, n: u64, name: &str) {
        self.bytes += n;
        let Ok(mut last) = self.last.lock() else { return };
        if last.elapsed() >= Duration::from_millis(90) {
            *last = Instant::now();
            drop(last);
            self.emit(name);
        }
    }
}

/* ================= 发现 ================= */

#[derive(Serialize, Deserialize, Clone)]
struct Announce {
    id: String,
    name: String,
    port: u16,
}

fn discovery(app: AppHandle, shared: Arc<Shared>) {
    thread::spawn(move || {
        let listener = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT)) {
            Ok(s) => s,
            Err(_) => return,
        };
        let _ = listener.set_read_timeout(Some(Duration::from_millis(500)));
        let sender = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
            Ok(s) => s,
            Err(_) => return,
        };
        let _ = sender.set_broadcast(true);

        let mut last_send = Instant::now() - ANNOUNCE_EVERY;
        let mut buf = [0u8; 1024];

        loop {
            if last_send.elapsed() >= ANNOUNCE_EVERY {
                let msg = Announce {
                    id: shared.id.lock().map(|g| g.clone()).unwrap_or_default(),
                    name: shared.device_name(),
                    port: shared.port.lock().map(|g| *g).unwrap_or(0),
                };
                if let Ok(bytes) = serde_json::to_vec(&msg) {
                    let _ = sender.send_to(&bytes, (Ipv4Addr::BROADCAST, DISCOVERY_PORT));
                }
                last_send = Instant::now();
            }

            if let Ok((n, from)) = listener.recv_from(&mut buf) {
                if let Ok(a) = serde_json::from_slice::<Announce>(&buf[..n]) {
                    let mine = shared.id.lock().map(|g| g.clone()).unwrap_or_default();
                    if a.id != mine && a.port > 0 {
                        if let Ok(mut peers) = shared.peers.lock() {
                            peers.insert(
                                a.id.clone(),
                                PeerRec { name: a.name, ip: from.ip().to_string(), port: a.port, seen: Instant::now() },
                            );
                        }
                    }
                }
            }

            if let Ok(mut peers) = shared.peers.lock() {
                peers.retain(|_, p| p.seen.elapsed() < PEER_TTL);
            }
            let _ = &app; // 保持句柄存活，后续可用于事件
        }
    });
}

#[tauri::command]
fn net_info(state: State<'_, Arc<Shared>>) -> SelfInfo {
    SelfInfo {
        id: state.id.lock().map(|g| g.clone()).unwrap_or_default(),
        name: state.device_name(),
        port: state.port.lock().map(|g| *g).unwrap_or(0),
        recv_dir: state.recv_dir.lock().map(|g| g.to_string_lossy().to_string()).unwrap_or_default(),
    }
}

#[tauri::command]
fn peers(state: State<'_, Arc<Shared>>) -> Vec<PeerDto> {
    let mut list: Vec<PeerDto> = state
        .peers
        .lock()
        .map(|m| {
            m.iter()
                .map(|(id, p)| PeerDto {
                    id: id.clone(),
                    name: p.name.clone(),
                    addr: p.ip.clone(),
                    port: p.port,
                    age_ms: p.seen.elapsed().as_millis() as u64,
                })
                .collect()
        })
        .unwrap_or_default();
    if let Ok(manual) = state.manual.lock() {
        for (i, m) in manual.iter().enumerate() {
            if list.iter().any(|p| p.addr == m.ip && p.port == m.port) {
                continue;
            }
            list.push(PeerDto {
                id: format!("manual-{i}"),
                name: m.name.clone(),
                addr: m.ip.clone(),
                port: m.port,
                age_ms: 0,
            });
        }
    }
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list
}

/// 手动添加设备（跨网段 / 广播被防火墙拦住时用）。
#[tauri::command]
fn add_peer(state: State<'_, Arc<Shared>>, addr: String, port: u16, name: Option<String>) -> Result<(), String> {
    let addr = addr.trim().to_string();
    if addr.is_empty() || port == 0 {
        return Err("地址或端口无效".into());
    }
    let mut manual = state.manual.lock().map_err(|e| e.to_string())?;
    if manual.iter().any(|m| m.ip == addr && m.port == port) {
        return Ok(());
    }
    manual.push(ManualPeer {
        name: name.unwrap_or_else(|| addr.clone()),
        ip: addr,
        port,
    });
    Ok(())
}

#[tauri::command]
fn remove_peer(state: State<'_, Arc<Shared>>, id: String) -> Result<(), String> {
    if let Some(idx) = id.strip_prefix("manual-").and_then(|n| n.parse::<usize>().ok()) {
        let mut manual = state.manual.lock().map_err(|e| e.to_string())?;
        if idx < manual.len() {
            manual.remove(idx);
        }
    }
    Ok(())
}

#[tauri::command]
fn transfer_cancel(state: State<'_, Arc<Shared>>) {
    state.cancel_send.store(true, Ordering::SeqCst);
}

#[tauri::command]
fn set_accept(state: State<'_, Arc<Shared>>, on: bool) {
    state.accept.store(on, Ordering::SeqCst);
}

#[tauri::command]
fn set_recv_dir(state: State<'_, Arc<Shared>>, dir: String) -> Result<(), String> {
    let p = PathBuf::from(dir);
    fs::create_dir_all(&p).map_err(|e| format!("创建目录失败：{e}"))?;
    if let Ok(mut g) = state.recv_dir.lock() {
        *g = p;
    }
    Ok(())
}

#[tauri::command]
fn open_path(path: String) -> Result<(), String> {
    if Path::new(&path).exists() {
        std::process::Command::new("explorer").arg(&path).spawn().map_err(|e| e.to_string())?;
        Ok(())
    } else {
        Err("未找到".into())
    }
}

/* ================= 发送 ================= */

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SendReport {
    peer: String,
    files: u64,
    bytes: u64,
    elapsed_ms: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StagedFile {
    path: String,
    name: String,
    size: u64,
    is_dir: bool,
    files: u64,
}

/// 待发送列表的元信息（大小 / 文件数），供界面展示。
#[tauri::command]
fn inspect_paths(paths: Vec<String>) -> Vec<StagedFile> {
    let mut out = Vec::new();
    for raw in paths {
        let p = PathBuf::from(&raw);
        if !p.exists() {
            continue;
        }
        let name = p
            .file_name()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_else(|| raw.clone());
        if p.is_file() {
            out.push(StagedFile {
                path: raw,
                name,
                size: fs::metadata(&p).map(|m| m.len()).unwrap_or(0),
                is_dir: false,
                files: 1,
            });
            continue;
        }
        let mut size = 0u64;
        let mut files = 0u64;
        for entry in WalkDir::new(&p).follow_links(false) {
            let Ok(entry) = entry else { continue };
            if entry.file_type().is_file() {
                files += 1;
                size += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
        out.push(StagedFile { path: raw, name, size, is_dir: true, files });
    }
    out
}

fn plan_files(paths: &[String]) -> Result<Vec<(PathBuf, String)>, String> {
    let mut plan: Vec<(PathBuf, String)> = Vec::new();
    for raw in paths {
        let p = PathBuf::from(raw);
        if !p.exists() {
            return Err(format!("源路径不存在：{raw}"));
        }
        let base = p
            .file_name()
            .map(|x| x.to_string_lossy().to_string())
            .ok_or_else(|| "路径无效".to_string())?;
        if p.is_file() {
            plan.push((p.clone(), base));
            continue;
        }
        for entry in WalkDir::new(&p).follow_links(false) {
            let entry = entry.map_err(|e| format!("读取失败：{e}"))?;
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry.path().strip_prefix(&p).map_err(|_| "路径无效".to_string())?;
            let name = format!("{}/{}", base, rel.to_string_lossy().replace('\\', "/"));
            plan.push((entry.path().to_path_buf(), name));
        }
    }
    if plan.is_empty() {
        return Err("没有可发送的文件".into());
    }
    Ok(plan)
}

fn resolve_peer(state: &State<'_, Arc<Shared>>, id: &str) -> Option<PeerRec> {
    if let Some(idx) = id.strip_prefix("manual-").and_then(|n| n.parse::<usize>().ok()) {
        if let Ok(manual) = state.manual.lock() {
            if let Some(m) = manual.get(idx) {
                return Some(PeerRec {
                    name: m.name.clone(),
                    ip: m.ip.clone(),
                    port: m.port,
                    seen: Instant::now(),
                });
            }
        }
    }
    state.peers.lock().ok().and_then(|m| m.get(id).cloned())
}

#[tauri::command]
fn send_paths(
    app: AppHandle,
    state: State<'_, Arc<Shared>>,
    peer_id: String,
    paths: Vec<String>,
) -> Result<SendReport, String> {
    let peer = resolve_peer(&state, &peer_id).ok_or_else(|| "设备已离线".to_string())?;
    state.cancel_send.store(false, Ordering::SeqCst);

    let plan = plan_files(&paths)?;

    let start = Instant::now();
    let stream =
        TcpStream::connect((peer.ip.as_str(), peer.port)).map_err(|e| format!("连接失败：{e}"))?;
    let _ = stream.set_nodelay(true);
    let mut writer = BufWriter::with_capacity(IO_BUF, stream);

    // batch 头：对方据此显示进度并决定落盘清单
    let meta: Vec<serde_json::Value> = plan
        .iter()
        .map(|(p, name)| {
            let size = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            serde_json::json!({ "name": name, "size": size })
        })
        .collect();
    let header = serde_json::json!({ "from": state.device_name(), "files": meta });
    writer
        .write_all(format!("{header}\n").as_bytes())
        .map_err(|e| format!("发送失败：{e}"))?;

    let mut tick = Tick::new(&app, "send", peer.name.clone(), plan.len() as u64);
    let mut sent_files = 0u64;
    let mut sent_bytes = 0u64;
    let mut buf = vec![0u8; IO_BUF];

    for (path, name) in &plan {
        let mut file = fs::File::open(path).map_err(|e| format!("无法读取 {}：{e}", name))?;
        loop {
            let n = file.read(&mut buf).map_err(|e| format!("读取失败：{e}"))?;
            if n == 0 {
                break;
            }
            if state.cancel_send.load(Ordering::SeqCst) {
                let _ = writer.flush();
                return Err("已取消".into());
            }
            writer.write_all(&buf[..n]).map_err(|e| format!("发送失败：{e}"))?;
            sent_bytes += n as u64;
            tick.add_bytes(n as u64, name);
        }
        sent_files += 1;
        tick.bump(name, 0);
    }

    writer
        .write_all(b"{\"done\":true}\n")
        .map_err(|e| format!("发送失败：{e}"))?;
    writer.flush().map_err(|e| format!("发送失败：{e}"))?;

    Ok(SendReport {
        peer: peer.name,
        files: sent_files,
        bytes: sent_bytes,
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

/* ================= 接收 ================= */

#[derive(Deserialize)]
struct FileMeta {
    name: String,
    size: u64,
}

#[derive(Deserialize)]
struct Batch {
    #[serde(default)]
    from: String,
    files: Vec<FileMeta>,
}

fn safe_rel(name: &str) -> Result<PathBuf, String> {
    let rel = Path::new(name);
    if rel.is_absolute() || name.contains(':') || name.starts_with("\\\\") {
        return Err(format!("收到不安全的路径：{name}"));
    }
    if rel.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("收到不安全的路径：{name}"));
    }
    Ok(rel.to_path_buf())
}

fn handle_incoming(app: AppHandle, shared: Arc<Shared>, stream: TcpStream) {
    if !shared.accept.load(Ordering::SeqCst) {
        return;
    }
    let _ = stream.set_nodelay(true);
    let mut reader = BufReader::with_capacity(IO_BUF, stream);

    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let Ok(batch) = serde_json::from_str::<Batch>(line.trim()) else { return };
    if batch.files.is_empty() {
        return;
    }

    let from = if batch.from.is_empty() { "未知设备".to_string() } else { batch.from };
    let base = shared.recv_dir.lock().map(|g| g.clone()).unwrap_or_else(|_| default_recv_dir());
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dir = unique_dir(&base.join(format!("{}-{}", sanitize(&from), stamp)));
    if fs::create_dir_all(&dir).is_err() {
        return;
    }

    let total: u64 = batch.files.iter().map(|f| f.size).sum();
    let mut tick = Tick::new(&app, "recv", from.clone(), batch.files.len() as u64);
    let mut buf = vec![0u8; IO_BUF];
    let mut written = 0u64;
    let mut count = 0u64;

    for f in &batch.files {
        let Ok(rel) = safe_rel(&f.name) else { return };
        let out = dir.join(rel);
        if let Some(parent) = out.parent() {
            if fs::create_dir_all(parent).is_err() {
                return;
            }
        }
        let Ok(mut file) = fs::File::create(&out) else { return };
        let mut left = f.size;
        while left > 0 {
            let want = left.min(IO_BUF as u64) as usize;
            let n = match reader.read(&mut buf[..want]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => break,
            };
            if file.write_all(&buf[..n]).is_err() {
                break;
            }
            left -= n as u64;
            written += n as u64;
            tick.add_bytes(n as u64, &f.name);
        }
        if file.flush().is_err() {
            break;
        }
        count += 1;
        tick.bump(&f.name, 0);
    }

    if shared.auto_share.load(Ordering::SeqCst) {
        let _ = add_shares(&shared, &[dir.to_string_lossy().to_string()]);
    }

    let payload = serde_json::json!({
        "dir": dir.to_string_lossy(),
        "peer": from,
        "files": count,
        "bytes": written,
        "total": total,
    });
    let _ = app.emit(EVT_INCOMING, payload.clone());

    // 广播给全家桶：Hub 会记进「最近」，Player 可自动入队
    let _ = shadowmoon_bus::Client::new("drop", "Drop", &["transfer", "stream"])
        .publish("drop.received", payload);
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

fn unique_dir(d: &Path) -> PathBuf {
    if !d.exists() {
        return d.to_path_buf();
    }
    let base = d.to_string_lossy().to_string();
    for i in 2..1000 {
        let c = PathBuf::from(format!("{base} ({i})"));
        if !c.exists() {
            return c;
        }
    }
    d.to_path_buf()
}

fn accept_loop(app: AppHandle, shared: Arc<Shared>, listener: TcpListener) {
    for stream in listener.incoming() {
        if let Ok(s) = stream {
            let a = app.clone();
            let sh = shared.clone();
            thread::spawn(move || handle_incoming(a, sh, s));
        }
    }
}

/* ================= 串流：局域网 HTTP ================= */

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ShareDto {
    id: String,
    name: String,
    size: u64,
    path: String,
    media: bool,
}

fn mime_of(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" | "md" | "log" => "text/plain; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "json" => "application/json",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn is_media(name: &str) -> bool {
    let m = mime_of(name);
    m.starts_with("video/") || m.starts_with("audio/")
}

/// 本机在局域网里的地址：连一个外部地址取 local_addr（不会真的发包）。
fn lan_ip() -> String {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|s| {
            s.connect("8.8.8.8:80")?;
            Ok(s.local_addr()?.ip().to_string())
        })
        .unwrap_or_else(|_| "127.0.0.1".into())
}

fn share_dto(sh: &Share) -> ShareDto {
    ShareDto {
        id: sh.id.clone(),
        name: sh.name.clone(),
        size: fs::metadata(&sh.path).map(|m| m.len()).unwrap_or(0),
        path: sh.path.to_string_lossy().to_string(),
        media: is_media(&sh.name),
    }
}

#[tauri::command]
fn stream_info(state: State<'_, Arc<Shared>>) -> serde_json::Value {
    serde_json::json!({
        "port": state.stream_port.lock().map(|g| *g).unwrap_or(0),
        "ip": lan_ip(),
        "count": state.shares.lock().map(|g| g.len()).unwrap_or(0),
        "code": state.code.lock().map(|g| g.clone()).unwrap_or_default(),
        "auth": state.auth.load(Ordering::SeqCst),
        "autoShare": state.auto_share.load(Ordering::SeqCst),
        "name": state.device_name(),
    })
}

/// 设备改名（会广播给同一网络的其他设备）。
#[tauri::command]
fn set_device_name(state: State<'_, Arc<Shared>>, name: String) -> Result<(), String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("名字不能为空".into());
    }
    if let Ok(mut g) = state.name.lock() {
        *g = name;
    }
    save_settings(&state.snapshot());
    Ok(())
}

/// 是否在接收完成后自动加入串流。
#[tauri::command]
fn set_auto_share(state: State<'_, Arc<Shared>>, on: bool) {
    state.auto_share.store(on, Ordering::SeqCst);
    save_settings(&state.snapshot());
}

/// 开关 / 更换访问码；code 传空则随机换一个。
#[tauri::command]
fn set_stream_auth(state: State<'_, Arc<Shared>>, enabled: bool, code: Option<String>) -> String {
    state.auth.store(enabled, Ordering::SeqCst);
    let next = match code {
        Some(c) if c.trim().len() == 4 => c.trim().to_string(),
        Some(_) => new_code(),
        None => state.code.lock().map(|g| g.clone()).unwrap_or_else(|_| new_code()),
    };
    if let Ok(mut g) = state.code.lock() {
        *g = next.clone();
    }
    save_settings(&state.snapshot());
    next
}

fn query_param(target: &str, key: &str) -> Option<String> {
    let q = target.split_once('?')?.1;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn authorized(shared: &Shared, target: &str) -> bool {
    if !shared.auth.load(Ordering::SeqCst) {
        return true;
    }
    let code = shared.code.lock().map(|g| g.clone()).unwrap_or_default();
    !code.is_empty() && query_param(target, "k").as_deref() == Some(code.as_str())
}

fn auth_page(name: &str) -> String {
    format!(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>Shadowmoon Drop</title>
<style>
:root{{color-scheme:dark}}
body{{margin:0;background:#050505;color:#e8e8e8;font:15px/1.6 -apple-system,"PingFang SC","Microsoft YaHei",sans-serif;padding:40px 20px}}
h1{{margin:0 0 4px;font-size:13px;letter-spacing:.18em}}
h1 span{{color:#c8a96a;font-weight:400}}
p{{color:#7a7a7a;font-size:12px;margin:0 0 20px}}
form{{display:flex;gap:8px}}
input{{flex:1;height:44px;padding:0 12px;font-size:20px;letter-spacing:.3em;text-align:center;border-radius:4px;border:1px solid #2a2a2a;background:#0d0d0d;color:#e8e8e8}}
button{{height:44px;padding:0 18px;border-radius:4px;border:1px solid #4a3d22;background:#141008;color:#c8a96a;font-size:14px}}
</style></head><body>
<h1>SHADOWMOON <span>DROP</span></h1>
<p>{name} · 需要访问码</p>
<form method="get" action="/"><input name="k" inputmode="numeric" maxlength="4" placeholder="····" autofocus><button>打开</button></form>
</body></html>"#,
        name = html_escape(name)
    )
}

#[tauri::command]
fn shares(state: State<'_, Arc<Shared>>) -> Vec<ShareDto> {
    state
        .shares
        .lock()
        .map(|g| g.iter().map(share_dto).collect())
        .unwrap_or_default()
}

/// 把文件/文件夹加入串流列表（文件夹展开为其中的文件）。
fn add_shares(shared: &Arc<Shared>, paths: &[String]) -> Result<(), String> {
    let mut list = shared.shares.lock().map_err(|e| e.to_string())?;
    let mut seq = shared.share_seq.lock().map_err(|e| e.to_string())?;
    let push = |list: &mut Vec<Share>, seq: &mut u64, path: PathBuf, name: String| {
        if list.iter().any(|s| s.path == path) {
            return;
        }
        *seq += 1;
        list.push(Share { id: format!("f{}", *seq), path, name });
    };
    for raw in paths {
        let p = PathBuf::from(raw);
        if !p.exists() {
            continue;
        }
        if p.is_file() {
            let name = p.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
            push(&mut list, &mut seq, p, name);
            continue;
        }
        for entry in WalkDir::new(&p).follow_links(false).into_iter().flatten() {
            if !entry.file_type().is_file() || list.len() >= 500 {
                continue;
            }
            let name = entry
                .path()
                .strip_prefix(&p)
                .map(|r| r.to_string_lossy().to_string())
                .unwrap_or_else(|_| entry.file_name().to_string_lossy().to_string());
            push(&mut list, &mut seq, entry.path().to_path_buf(), name);
        }
    }
    Ok(())
}

/// 把文件/文件夹加入串流列表（文件夹展开为其中的文件）。
#[tauri::command]
fn share_add(state: State<'_, Arc<Shared>>, paths: Vec<String>) -> Result<Vec<ShareDto>, String> {
    let inner = state.inner();
    let before = state.shares.lock().map(|g| g.len()).unwrap_or(0);
    add_shares(&inner, &paths)?;
    let after = state.shares.lock().map(|g| g.len()).unwrap_or(0);
    if after == before {
        return Err("没有可分享的文件".into());
    }
    Ok(shares(state))
}

#[tauri::command]
fn share_remove(state: State<'_, Arc<Shared>>, id: String) -> Vec<ShareDto> {
    if let Ok(mut list) = state.shares.lock() {
        list.retain(|s| s.id != id);
    }
    shares(state)
}

#[tauri::command]
fn share_clear(state: State<'_, Arc<Shared>>) -> Vec<ShareDto> {
    if let Ok(mut list) = state.shares.lock() {
        list.clear();
    }
    Vec::new()
}

fn respond(stream: &mut TcpStream, status: &str, ctype: &str, body: &[u8], extra: &str) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n{extra}Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn respond_404(stream: &mut TcpStream) {
    respond(stream, "404 Not Found", "text/plain; charset=utf-8", b"404", "");
}

/// 解析 `bytes=start-end`；返回闭区间。
fn parse_range(header: &str, len: u64) -> Option<(u64, u64)> {
    let spec = header.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (a, b) = first.split_once('-')?;
    if a.is_empty() {
        // 后缀形式：末尾 N 字节
        let n: u64 = b.trim().parse().ok()?;
        if n == 0 || len == 0 {
            return None;
        }
        let start = len.saturating_sub(n);
        return Some((start, len - 1));
    }
    let start: u64 = a.trim().parse().ok()?;
    if start >= len {
        return None;
    }
    let end = if b.trim().is_empty() {
        len - 1
    } else {
        b.trim().parse::<u64>().ok()?.min(len - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn serve_file(stream: &mut TcpStream, sh: &Share, range: Option<&str>, head_only: bool) {
    let Ok(meta) = fs::metadata(&sh.path) else {
        respond_404(stream);
        return;
    };
    let len = meta.len();
    let ctype = mime_of(&sh.name);
    let picked = range.and_then(|r| parse_range(r, len));

    match picked {
        Some((start, end)) => {
            let count = end - start + 1;
            let extra = format!(
                "Content-Range: bytes {start}-{end}/{len}\r\nAccept-Ranges: bytes\r\n"
            );
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: {ctype}\r\nContent-Length: {count}\r\n{extra}Connection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
            if head_only {
                return;
            }
            if let Ok(mut f) = fs::File::open(&sh.path) {
                if f.seek(SeekFrom::Start(start)).is_ok() {
                    let mut left = count;
                    let mut buf = vec![0u8; 64 * 1024];
                    while left > 0 {
                        let want = left.min(buf.len() as u64) as usize;
                        match f.read(&mut buf[..want]) {
                            Ok(0) => break,
                            Ok(n) => {
                                if stream.write_all(&buf[..n]).is_err() {
                                    return;
                                }
                                left -= n as u64;
                            }
                            Err(_) => return,
                        }
                    }
                }
            }
        }
        None => {
            let extra = "Accept-Ranges: bytes\r\n";
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {len}\r\n{extra}Connection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
            if head_only {
                return;
            }
            if let Ok(mut f) = fs::File::open(&sh.path) {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    match f.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).is_err() {
                                return;
                            }
                        }
                        Err(_) => return,
                    }
                }
            }
        }
    }
}

fn html_index(list: &[Share], host: &str) -> String {
    let mut items = String::new();
    for sh in list {
        let size = fs::metadata(&sh.path).map(|m| m.len()).unwrap_or(0);
        let tag = if is_media(&sh.name) { "PLAY" } else { "FILE" };
        items.push_str(&format!(
            "<li><a href=\"/f/{id}\"><span class=t>{tag}</span><span class=n>{name}</span><span class=s>{size}</span></a></li>",
            id = sh.id,
            tag = tag,
            name = html_escape(&sh.name),
            size = human(size),
        ));
    }
    if items.is_empty() {
        items.push_str("<li class=empty>还没有分享任何文件</li>");
    }
    format!(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Shadowmoon Drop · {host}</title>
<style>
:root{{color-scheme:dark}}
*{{box-sizing:border-box}}
body{{margin:0;background:#050505;color:#e8e8e8;font:15px/1.6 -apple-system,"PingFang SC","Microsoft YaHei",sans-serif}}
header{{padding:22px 18px 14px;border-bottom:1px solid #1e1e1e}}
h1{{margin:0;font-size:13px;letter-spacing:.18em;font-weight:600}}
h1 span{{color:#c8a96a;font-weight:400}}
p{{margin:6px 0 0;color:#7a7a7a;font-size:12px}}
ul{{list-style:none;margin:0;padding:8px}}
li a{{display:flex;gap:10px;align-items:center;padding:12px 10px;border:1px solid #1a1a1a;border-radius:4px;margin:6px 0;color:#e8e8e8;text-decoration:none;background:#0d0d0d}}
li a:active{{border-color:#c8a96a;background:#141008}}
.t{{flex:none;font-size:9px;letter-spacing:.1em;color:#c8a96a;border:1px solid #4a3d22;padding:2px 5px;border-radius:2px}}
.n{{flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}}
.s{{flex:none;color:#7a7a7a;font-size:11px}}
.empty{{color:#666;padding:28px 12px;text-align:center}}
</style></head><body>
<header><h1>SHADOWMOON <span>DROP</span></h1><p>{host} · {n} 个文件</p></header>
<ul>{items}</ul></body></html>"#,
        host = html_escape(host),
        n = list.len(),
        items = items,
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn human(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

fn handle_http(shared: Arc<Shared>, mut stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let Ok(clone) = stream.try_clone() else { return };
    let mut reader = BufReader::new(clone);

    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let path = target.split('?').next().unwrap_or("/").to_string();

    let mut range: Option<String> = None;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.eq_ignore_ascii_case("range") {
                range = Some(v.trim().to_string());
            }
        }
    }

    if (path == "/" || path.starts_with("/f/")) && !authorized(&shared, &target) {
        let body = auth_page(&shared.device_name());
        respond(&mut stream, "401 Unauthorized", "text/html; charset=utf-8", body.as_bytes(), "");
        return;
    }

    if path == "/" {
        let list: Vec<Share> = shared.shares.lock().map(|g| g.clone()).unwrap_or_default();
        let body = html_index(&list, &lan_ip());
        respond(&mut stream, "200 OK", "text/html; charset=utf-8", body.as_bytes(), "");
        return;
    }

    if let Some(id) = path.strip_prefix("/f/") {
        let found = shared
            .shares
            .lock()
            .ok()
            .and_then(|g| g.iter().find(|s| s.id == id).cloned());
        match found {
            Some(sh) => serve_file(&mut stream, &sh, range.as_deref(), method == "HEAD"),
            None => respond_404(&mut stream),
        }
        return;
    }

    respond_404(&mut stream);
}

fn start_stream_server(_app: AppHandle, shared: Arc<Shared>) {
    thread::spawn(move || {
        let mut listener = None;
        for port in 47900..47912u16 {
            if let Ok(l) = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)) {
                if let Ok(mut g) = shared.stream_port.lock() {
                    *g = port;
                }
                listener = Some(l);
                break;
            }
        }
        let Some(listener) = listener else { return };
        for stream in listener.incoming() {
            if let Ok(s) = stream {
                let sh = shared.clone();
                thread::spawn(move || handle_http(sh, s));
            }
        }
    });
}

/* ================= 入口 ================= */

/* ---------------- 年度整活契约 ---------------- */
// 状态存在 %LOCALAPPDATA%\Shadowmoon\covenant.json，15 个应用共用一份。
// crate 零依赖，这里用一个 view 结构补上 serde 序列化。

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CovenantView {
    launches: u32,
    answered: bool,
    accepted: bool,
    never_ask: bool,
    should_ask: bool,
    first_seen: String,
}

impl From<shadowmoon_covenant::Covenant> for CovenantView {
    fn from(c: shadowmoon_covenant::Covenant) -> Self {
        Self {
            launches: c.launches,
            answered: c.answered,
            accepted: c.accepted,
            never_ask: c.never_ask,
            should_ask: c.should_ask(),
            first_seen: c.first_seen,
        }
    }
}

#[tauri::command]
fn covenant_launch() -> CovenantView {
    shadowmoon_covenant::bump_launch().into()
}

#[tauri::command]
fn covenant_answer(accepted: bool, never: bool) -> CovenantView {
    shadowmoon_covenant::answer(accepted, never).into()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .setup(|app| {
            let shared = Arc::new(Shared::new());
            let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
            if let Ok(addr) = listener.local_addr() {
                if let Ok(mut port) = shared.port.lock() {
                    *port = addr.port();
                }
            }
            accept_loop(app.handle().clone(), shared.clone(), listener);
            discovery(app.handle().clone(), shared.clone());
            start_stream_server(app.handle().clone(), shared.clone());
            app.manage(shared);

            // 注册到协作总线（没有宿主时静默跳过，不影响收发）
            let bus = shadowmoon_bus::Client::new("drop", "Drop", &["transfer", "stream"]);
            std::thread::spawn(move || {
                let _ = bus.hello();
                let _ = bus.publish("drop.ready", serde_json::json!({ "v": 1 }));
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(10));
                    if !bus.hello() {
                        break;
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            win_minimize,
            win_toggle_maximize,
            win_close,
            prefs_get,
            prefs_set,
            net_info,
            peers,
            set_accept,
            set_recv_dir,
            send_paths,
            inspect_paths,
            transfer_cancel,
            add_peer,
            remove_peer,
            open_path,
            shares,
            share_add,
            share_remove,
            share_clear,
            stream_info,
            set_device_name,
            set_auto_share,
            set_stream_auth,
            covenant_launch,
            covenant_answer
        
        ])
        .run(tauri::generate_context!())
        .expect("error while running Shadowmoon Drop");
}

/* ================= 单元测试 ================= */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_receive_paths() {
        assert!(safe_rel("a/b.txt").is_ok());
        assert!(safe_rel("../evil.txt").is_err());
        assert!(safe_rel("a/../../evil.txt").is_err());
        assert!(safe_rel("C:/Windows/x.exe").is_err());
        assert!(safe_rel("\\\\server\\share\\x").is_err());
    }

    #[test]
    fn sanitizes_device_names_for_folders() {
        assert_eq!(sanitize("DESKTOP-1A2B"), "DESKTOP-1A2B");
        assert_eq!(sanitize("我的电脑"), "我的电脑");
        assert_eq!(sanitize("a/b:c*d"), "a_b_c_d");
    }

    #[test]
    fn parses_query_code() {
        assert_eq!(query_param("/?k=1234", "k").as_deref(), Some("1234"));
        assert_eq!(query_param("/f/f1?k=9999&x=1", "k").as_deref(), Some("9999"));
        assert_eq!(query_param("/", "k"), None);
        assert_eq!(query_param("/?x=1", "k"), None);
    }

    #[test]
    fn parses_range_headers() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=100-", 1000), Some((100, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=0-99999", 1000), Some((0, 999)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("garbage", 1000), None);
        assert_eq!(parse_range("bytes=5-1", 1000), None);
    }

    #[test]
    fn plans_files_from_directory() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".test-tmp").join("plan");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.txt"), b"x").unwrap();
        fs::write(dir.join("sub").join("b.txt"), b"yy").unwrap();

        let plan = plan_files(&[dir.to_string_lossy().to_string()]).unwrap();
        let names: Vec<String> = plan.iter().map(|(_, n)| n.clone()).collect();
        assert!(names.iter().any(|n| n.ends_with("a.txt")), "{names:?}");
        assert!(names.iter().any(|n| n.ends_with("sub/b.txt")), "{names:?}");
        let _ = fs::remove_dir_all(&dir);
    }
}
