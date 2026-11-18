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

struct Shared {
    id: Mutex<String>,
    name: String,
    port: Mutex<u16>,
    peers: Mutex<HashMap<String, PeerRec>>,
    recv_dir: Mutex<PathBuf>,
    accept: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        let name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Shadowmoon".into());
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let id = format!("{:x}-{:x}", std::process::id(), seed);
        let recv = default_recv_dir();
        let _ = fs::create_dir_all(&recv);
        Self {
            id: Mutex::new(id),
            name,
            port: Mutex::new(0),
            peers: Mutex::new(HashMap::new()),
            recv_dir: Mutex::new(recv),
            accept: AtomicBool::new(true),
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
                    name: shared.name.clone(),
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
        name: state.name.clone(),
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
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list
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

#[tauri::command]
fn send_paths(
    app: AppHandle,
    state: State<'_, Arc<Shared>>,
    peer_id: String,
    paths: Vec<String>,
) -> Result<SendReport, String> {
    let peer = state
        .peers
        .lock()
        .ok()
        .and_then(|m| m.get(&peer_id).cloned())
        .ok_or_else(|| "设备已离线".to_string())?;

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
    let header = serde_json::json!({ "from": state.name, "files": meta });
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

    let _ = app.emit(
        EVT_INCOMING,
        serde_json::json!({
            "dir": dir.to_string_lossy(),
            "peer": from,
            "files": count,
            "bytes": written,
            "total": total,
        }),
    );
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

/* ================= 入口 ================= */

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
            app.manage(shared);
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
            open_path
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
