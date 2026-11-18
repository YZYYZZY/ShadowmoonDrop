import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";
import { PreferenceControls, useI18n } from "./lib/i18n";
import { fmtSize, isShell, progressPct } from "./lib/format";
import QrModal from "./components/QrModal";
import {
  CloseIcon,
  DeviceIcon,
  DirIcon,
  FileIcon,
  FolderOpenIcon,
  MaxIcon,
  MinIcon,
  ReceiveIcon,
  SendIcon,
} from "./components/icons";

interface SelfInfo {
  id: string;
  name: string;
  port: number;
  recvDir: string;
}

interface Peer {
  id: string;
  name: string;
  addr: string;
  port: number;
  ageMs: number;
}

interface Staged {
  path: string;
  name: string;
  size: number;
  isDir: boolean;
  files: number;
}

interface Progress {
  dir: "send" | "recv";
  peer: string;
  done: number;
  total: number;
  bytes: number;
  name: string;
  elapsedMs: number;
}

interface SendReport {
  peer: string;
  files: number;
  bytes: number;
  elapsedMs: number;
}

interface Incoming {
  dir: string;
  peer: string;
  files: number;
  bytes: number;
  total: number;
}

interface Share {
  id: string;
  name: string;
  size: number;
  path: string;
  media: boolean;
}

interface StreamInfo {
  port: number;
  ip: string;
  count: number;
  code: string;
  auth: boolean;
  autoShare: boolean;
  name: string;
}

type XferStatus = "done" | "fail";
interface Transfer {
  id: number;
  dir: "send" | "recv";
  peer: string;
  files: number;
  bytes: number;
  status: XferStatus;
  folder?: string;
}

type Toast = { kind: "ok" | "bad"; text: string } | null;

let nextId = 1;

export default function App() {
  const { t, td } = useI18n();

  const [info, setInfo] = useState<SelfInfo | null>(null);
  const [peers, setPeers] = useState<Peer[]>([]);
  const [staged, setStaged] = useState<Staged[]>([]);
  const [transfers, setTransfers] = useState<Transfer[]>(() => {
    try {
      const raw = localStorage.getItem("shadowmoon.drop.transfers");
      const list = raw ? (JSON.parse(raw) as Transfer[]) : [];
      return Array.isArray(list) ? list.slice(0, 50) : [];
    } catch {
      return [];
    }
  });
  const [progress, setProgress] = useState<Progress | null>(null);
  const [accept, setAccept] = useState(true);
  const [tab, setTab] = useState<"xfer" | "stream">("xfer");
  const [stream, setStream] = useState<StreamInfo | null>(null);
  const [shareList, setShareList] = useState<Share[]>([]);
  const [manualOpen, setManualOpen] = useState(false);
  const [mAddr, setMAddr] = useState("");
  const [mPort, setMPort] = useState("");
  const [showQr, setShowQr] = useState(false);
  const [renaming, setRenaming] = useState(false);
  const [draftName, setDraftName] = useState("");

  const [dragOver, setDragOver] = useState(false);
  const [toast, setToast] = useState<Toast>(null);

  useEffect(() => {
    if (!toast) return;
    const id = window.setTimeout(() => setToast(null), 2800);
    return () => window.clearTimeout(id);
  }, [toast]);

  const notify = useCallback((kind: "ok" | "bad", text: string) => setToast({ kind, text }), []);

  useEffect(() => {
    try {
      localStorage.setItem("shadowmoon.drop.transfers", JSON.stringify(transfers.slice(0, 50)));
    } catch {
      /* 忽略 */
    }
  }, [transfers]);

  /* ---- 本机信息与设备轮询 ---- */
  useEffect(() => {
    if (!isShell()) {
      // 浏览器预览：用示例数据展示界面结构
      setInfo({ id: "DEMO", name: "DESKTOP-8F2A", port: 51820, recvDir: "C:\\Users\\ASUS\\Downloads\\Shadowmoon Drop" });
      setPeers([
        { id: "DEMO-1", name: "MacBook-Pro", addr: "192.168.1.24", port: 51821, ageMs: 400 },
        { id: "DEMO-2", name: "iPhone-15", addr: "192.168.1.31", port: 51822, ageMs: 1200 },
      ]);
      setStream({ ip: "192.168.1.23", port: 47900, count: 2, code: "4821", auth: true, autoShare: true, name: "DESKTOP-8F2A" });
      setShareList([
        { id: "f1", name: "旅行纪录片.mp4", size: 1_284_000_000, path: "D:\\Media\\旅行纪录片.mp4", media: true },
        { id: "f2", name: "设计稿.pdf", size: 8_400_000, path: "D:\\Docs\\设计稿.pdf", media: false },
      ]);
      return;
    }
    let alive = true;
    invoke<SelfInfo>("net_info")
      .then((i) => alive && setInfo(i))
      .catch(() => undefined);
    const poll = () => {
      invoke<Peer[]>("peers")
        .then((list) => alive && setPeers(list))
        .catch(() => undefined);
    };
    poll();
    const timer = window.setInterval(poll, 2000);
    invoke<StreamInfo>("stream_info")
      .then((i) => alive && setStream(i))
      .catch(() => undefined);
    invoke<Share[]>("shares")
      .then((list) => alive && setShareList(list))
      .catch(() => undefined);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, []);

  /* ---- 传输进度与接收完成 ---- */
  useEffect(() => {
    if (!isShell()) return;
    let offs: Array<() => void> = [];
    Promise.all([
      listen<Progress>("drop:progress", (e) => setProgress(e.payload)),
      listen<Incoming>("drop:incoming", (e) => {
        const p = e.payload;
        setTransfers((prev) => [
          {
            id: nextId++,
            dir: "recv",
            peer: p.peer,
            files: p.files,
            bytes: p.bytes,
            status: "done",
            folder: p.dir,
          },
          ...prev,
        ]);
        notify("ok", t("已接收 {n} 个文件 · {size}", { n: p.files, size: fmtSize(p.bytes) }));
      }),
    ])
      .then((fns) => {
        offs = fns;
      })
      .catch(() => undefined);
    return () => offs.forEach((f) => f());
  }, [notify, t]);

  /* ---- 待发送清单 ---- */
  const stage = useCallback((paths: string[]) => {
    if (!isShell()) {
      notify("bad", t("预览模式：拖放与传输需要桌面外壳"));
      return;
    }
    if (paths.length === 0) return;
    invoke<Staged[]>("inspect_paths", { paths })
      .then((list) => {
        setStaged((prev) => {
          const seen = new Set(prev.map((s) => s.path));
          return [...prev, ...list.filter((s) => !seen.has(s.path))];
        });
      })
      .catch((e) => notify("bad", td(String(e))));
  }, [notify, t, td]);

  /* ---- 桌面拖放 ---- */
  useEffect(() => {
    if (!isShell()) return;
    let off: (() => void) | undefined;
    import("@tauri-apps/api/webview").then(({ getCurrentWebview }) => {
      getCurrentWebview()
        .onDragDropEvent((event) => {
          const p = event.payload;
          if (p.type === "over") setDragOver(true);
          else if (p.type === "leave") setDragOver(false);
          else if (p.type === "drop") {
            setDragOver(false);
            stage(p.paths);
          }
        })
        .then((fn) => {
          off = fn;
        })
        .catch(() => undefined);
    });
    return () => off?.();
  }, [stage]);

  const browse = useCallback(
    async (dir: boolean) => {
      if (!isShell()) {
        notify("bad", t("预览模式：拖放与传输需要桌面外壳"));
        return;
      }
      try {
        const picked = await openFileDialog({ multiple: true, directory: dir, title: dir ? t("选择文件夹") : t("选择文件") });
        if (!picked) return;
        stage(Array.isArray(picked) ? picked : [picked]);
      } catch {
        /* 取消 */
      }
    },
    [notify, stage, t]
  );

  /* ---- 发送 ---- */
  const send = useCallback(
    async (peer: Peer) => {
      if (staged.length === 0) {
        notify("bad", t("没有可发送的文件"));
        return;
      }
      const paths = staged.map((s) => s.path);
      setProgress({ dir: "send", peer: peer.name, done: 0, total: staged.length, bytes: 0, name: "", elapsedMs: 0 });
      try {
        const r = await invoke<SendReport>("send_paths", { peerId: peer.id, paths });
        setTransfers((prev) => [
          { id: nextId++, dir: "send", peer: peer.name, files: r.files, bytes: r.bytes, status: "done" },
          ...prev,
        ]);
        notify("ok", t("已发送 {n} 个文件 · {size}", { n: r.files, size: fmtSize(r.bytes) }));
        setStaged([]);
      } catch (e) {
        const msg = td(String(e));
        setTransfers((prev) => [
          { id: nextId++, dir: "send", peer: peer.name, files: 0, bytes: 0, status: "fail" },
          ...prev,
        ]);
        notify("bad", t("发送失败：{msg}", { msg }));
      } finally {
        setProgress(null);
      }
    },
    [notify, staged, t, td]
  );

  const toggleAccept = useCallback(async () => {
    const next = !accept;
    setAccept(next);
    if (isShell()) await invoke("set_accept", { on: next }).catch(() => undefined);
  }, [accept]);

  const chooseRecv = useCallback(async () => {
    if (!isShell()) return;
    try {
      const picked = await openFileDialog({ directory: true, title: t("选择接收目录") });
      if (typeof picked !== "string") return;
      await invoke("set_recv_dir", { dir: picked });
      setInfo((prev) => (prev ? { ...prev, recvDir: picked } : prev));
    } catch (e) {
      notify("bad", t("目录不可用：{msg}", { msg: td(String(e)) }));
    }
  }, [notify, t, td]);

  const openFolder = useCallback(
    async (path?: string) => {
      const target = path ?? info?.recvDir;
      if (!target || !isShell()) return;
      await invoke("open_path", { path: target }).catch((e) => notify("bad", td(String(e))));
    },
    [info, notify, td]
  );

  const baseUrl = stream && stream.port > 0 ? `http://${stream.ip}:${stream.port}` : "";
  const codeQuery = stream?.auth && stream.code ? `?k=${stream.code}` : "";
  const entryUrl = baseUrl ? `${baseUrl}/${codeQuery}` : "";

  const copy = useCallback(
    async (text: string) => {
      if (!text) return;
      try {
        await navigator.clipboard.writeText(text);
        notify("ok", t("已复制"));
      } catch {
        notify("bad", t("复制失败"));
      }
    },
    [notify, t]
  );

  const sharePaths = useCallback(
    async (paths: string[]) => {
      if (!isShell()) {
        notify("bad", t("预览模式：拖放与传输需要桌面外壳"));
        return;
      }
      try {
        const list = await invoke<Share[]>("share_add", { paths });
        setShareList(list);
        notify("ok", t("已加入串流"));
      } catch (e) {
        notify("bad", td(String(e)));
      }
    },
    [notify, t, td]
  );

  const setAuth = useCallback(
    async (enabled: boolean, rotate = false) => {
      if (!isShell()) {
        setStream((prev) => (prev ? { ...prev, auth: enabled } : prev));
        return;
      }
      try {
        const code = await invoke<string>("set_stream_auth", { enabled, code: rotate ? "rotate" : null });
        setStream((prev) => (prev ? { ...prev, auth: enabled, code } : prev));
      } catch {
        /* 忽略 */
      }
    },
    []
  );

  const setAutoShare = useCallback(async (on: boolean) => {
    setStream((prev) => (prev ? { ...prev, autoShare: on } : prev));
    if (isShell()) await invoke("set_auto_share", { on }).catch(() => undefined);
  }, []);

  const saveName = useCallback(async () => {
    const name = draftName.trim();
    setRenaming(false);
    if (!name || !isShell()) return;
    try {
      await invoke("set_device_name", { name });
      setInfo((prev) => (prev ? { ...prev, name } : prev));
      notify("ok", t("设备名已更新"));
    } catch (e) {
      notify("bad", td(String(e)));
    }
  }, [draftName, notify, t, td]);

  const removeShare = useCallback(async (id: string) => {
    const list = await invoke<Share[]>("share_remove", { id }).catch(() => null);
    if (list) setShareList(list);
  }, []);

  const clearShares = useCallback(async () => {
    const list = await invoke<Share[]>("share_clear").catch(() => []);
    setShareList(list);
  }, []);

  const addManual = useCallback(async () => {
    const port = Number(mPort);
    if (!mAddr.trim() || !port) {
      notify("bad", t("地址或端口无效"));
      return;
    }
    try {
      await invoke("add_peer", { addr: mAddr.trim(), port, name: null });
      const list = await invoke<Peer[]>("peers");
      setPeers(list);
      setManualOpen(false);
      setMAddr("");
      setMPort("");
    } catch (e) {
      notify("bad", td(String(e)));
    }
  }, [mAddr, mPort, notify, t, td]);

  const cancelSend = useCallback(async () => {
    if (isShell()) await invoke("transfer_cancel").catch(() => undefined);
  }, []);

  const winAction = useCallback(
    async (action: "minimize" | "maximize" | "close") => {
      if (!isShell()) return;
      try {
        if (action === "minimize") await invoke("win_minimize");
        else if (action === "close") await invoke("win_close");
        else await invoke("win_toggle_maximize");
      } catch (e) {
        notify("bad", t("窗口操作失败：{msg}", { msg: td(String(e)) }));
      }
    },
    [notify, t, td]
  );

  const stagedTotal = useMemo(
    () => staged.reduce((acc, s) => ({ size: acc.size + s.size, files: acc.files + s.files }), { size: 0, files: 0 }),
    [staged]
  );

  const pct = progress ? progressPct(progress.done, progress.total) : 0;
  const speed = progress && progress.elapsedMs > 200 ? progress.bytes / (progress.elapsedMs / 1000) : 0;

  return (
    <div className="app">
      <header className="topbar">
        <div className="brand"><i />SHADOWMOON <small>DROP</small></div>
        <div className="spacer" data-tauri-drag-region />
        <button className={`accept${accept ? " on" : ""}`} onClick={() => void toggleAccept()}>
          <i />
          {accept ? t("接收中") : t("暂停接收")}
        </button>
        <span className="tag">{t("拖拽即发送，局域网直传")}</span>
        <PreferenceControls />
        <div className="win-controls">
          <button className="wc" aria-label={t("最小化")} onClick={() => void winAction("minimize")}><MinIcon /></button>
          <button className="wc" aria-label={t("最大化")} onClick={() => void winAction("maximize")}><MaxIcon /></button>
          <button className="wc close" aria-label={t("关闭")} onClick={() => void winAction("close")}><CloseIcon /></button>
        </div>
      </header>

      <div className="main">
        <section className="left">
          {/* 待发送 */}
          <div className={`stage${dragOver ? " over" : ""}`}>
            <div className="stage-head">
              <span className="label">{t("待发送")}</span>
              {staged.length > 0 && (
                <span className="mono n">
                  {t("{n} 个文件 · {size}", { n: stagedTotal.files, size: fmtSize(stagedTotal.size) })}
                </span>
              )}
              <div className="spacer" />
              <button className="icon-btn" onClick={() => void browse(false)}>{t("选择文件")}</button>
              <button className="icon-btn" onClick={() => void browse(true)}>{t("选择文件夹")}</button>
              {staged.length > 0 && (
                <button className="icon-btn" onClick={() => setStaged([])}>{t("清空")}</button>
              )}
            </div>

            {staged.length === 0 ? (
              <div className="dz" onClick={() => void browse(false)} role="button" tabIndex={0}>
                <div className="dz-icon"><SendIcon size={22} /></div>
                <div className="dz-title">{t("把文件或文件夹拖进窗口")}</div>
                <div className="dz-sub">{t("同一 Wi-Fi 下的设备会自动出现，无需配对")}</div>
              </div>
            ) : (
              <div className="stage-list">
                {staged.map((s) => (
                  <div key={s.path} className="chip" title={s.path}>
                    <span className="chip-ico">{s.isDir ? <DirIcon /> : <FileIcon />}</span>
                    <span className="chip-name">{s.name}</span>
                    <span className="chip-size mono">{fmtSize(s.size)}</span>
                    <button
                      className="chip-x"
                      aria-label={t("移除")}
                      title={t("移除")}
                      onClick={() => setStaged((prev) => prev.filter((x) => x.path !== s.path))}
                    >
                      <CloseIcon size={9} />
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>

          {/* 设备 */}
          <div className="devices-head">
            <span className="label">{t("附近设备")}</span>
            <span className="mono n">{peers.length}</span>
            <div className="spacer" />
            <button className="link" onClick={() => setManualOpen((v) => !v)}>{t("手动添加")}</button>
          </div>
          {manualOpen && (
            <div className="manual">
              <input
                className="search"
                value={mAddr}
                placeholder={t("对方 IP")}
                onChange={(e) => setMAddr(e.target.value)}
              />
              <input
                className="search port"
                value={mPort}
                placeholder={t("端口")}
                onChange={(e) => setMPort(e.target.value.replace(/[^0-9]/g, ""))}
              />
              <button className="btn primary sm" onClick={() => void addManual()}>{t("添加")}</button>
            </div>
          )}
          <div className="devices">
            {peers.length === 0 && (
              <div className="empty">
                <div className="scan" />
                {t("正在搜索附近设备…")}
                <span className="empty-sub">{t("同一 Wi-Fi 下运行 Drop 的设备会自动出现")}</span>
              </div>
            )}
            {peers.map((p) => (
              <div key={p.id} className="dev">
                <div className="dev-ico"><DeviceIcon size={15} /></div>
                <div className="dev-body">
                  <div className="dev-name" title={p.name}>{p.name}</div>
                  <div className="dev-addr mono">{p.addr}:{p.port}</div>
                </div>
                <button
                  className="btn primary sm"
                  disabled={staged.length === 0 || !!progress}
                  title={t("发送到这台")}
                  onClick={() => void send(p)}
                >
                  <SendIcon /> {t("发送")}
                </button>
              </div>
            ))}
          </div>
        </section>

        {/* 传输记录 */}
        <aside className="side">
          <div className="side-head">
            <div className="seg xs">
              <button className={tab === "xfer" ? "on" : ""} onClick={() => setTab("xfer")}>{t("传输")}</button>
              <button className={tab === "stream" ? "on" : ""} onClick={() => setTab("stream")}>{t("串流")}</button>
            </div>
            <div className="spacer" />
            {tab === "xfer" && transfers.length > 0 && (
              <button className="link" onClick={() => setTransfers([])}>{t("全部清空")}</button>
            )}
            {tab === "stream" && shareList.length > 0 && (
              <button className="link" onClick={() => void clearShares()}>{t("全部清空")}</button>
            )}
          </div>

          {tab === "xfer" ? (
            <>
              {progress && (
                <div className={`xfer busy ${progress.dir}`}>
                  <div className="xfer-ico">
                    {progress.dir === "send" ? <SendIcon /> : <ReceiveIcon />}
                  </div>
                  <div className="xfer-body">
                    <div className="xfer-title">
                      {progress.dir === "send"
                        ? t("发送给 {name}", { name: progress.peer })
                        : t("接收自 {name}", { name: progress.peer })}
                    </div>
                    <div className="bar">
                      <i style={progress.total ? { width: `${pct}%` } : undefined} />
                    </div>
                    <div className="xfer-meta mono">
                      <b>{progress.total ? `${pct}%` : "—"}</b>
                      <span>{fmtSize(progress.bytes)}{speed > 0 ? "/s" : ""}</span>
                      <span className="ellipsis">{progress.name}</span>
                    </div>
                  </div>
                  {progress.dir === "send" && (
                    <button className="icon-btn" title={t("取消")} onClick={() => void cancelSend()}>
                      {t("取消")}
                    </button>
                  )}
                </div>
              )}

              <div className="xfers">
                {transfers.length === 0 && !progress && <div className="empty">{t("暂无传输")}</div>}
                {transfers.map((x) => (
                  <div key={x.id} className={`xfer ${x.dir} ${x.status}`}>
                    <div className="xfer-ico">{x.dir === "send" ? <SendIcon /> : <ReceiveIcon />}</div>
                    <div className="xfer-body">
                      <div className="xfer-title">
                        {x.dir === "send" ? t("发送给 {name}", { name: x.peer }) : t("接收自 {name}", { name: x.peer })}
                      </div>
                      <div className="xfer-meta mono">
                        {t("{n} 个文件 · {size}", { n: x.files, size: fmtSize(x.bytes) })}
                      </div>
                    </div>
                    {x.dir === "recv" && x.folder && (
                      <button className="icon-btn" title={t("打开目录")} onClick={() => void openFolder(x.folder)}>
                        <FolderOpenIcon />
                      </button>
                    )}
                    {x.status === "fail" && <span className="pill bad">{t("失败")}</span>}
                  </div>
                ))}
              </div>
            </>
          ) : (
            <div className="stream">
              <div className="stream-url">
                <span className="label">{t("局域网地址")}</span>
                <div className="url-row">
                  <code className="mono ellipsis" title={entryUrl}>{entryUrl || t("串流服务未启动")}</code>
                  <button className="btn sm" disabled={!baseUrl} onClick={() => void copy(entryUrl)}>{t("复制")}</button>
                </div>
                <div className="hint">{t("手机连同一个 Wi-Fi，用浏览器打开就能播放或下载")}</div>
                <div className="auth-row">
                  <label className="check">
                    <input
                      type="checkbox"
                      checked={!!stream?.auth}
                      onChange={(e) => void setAuth(e.target.checked)}
                    />
                    <span>{t("需要访问码")}</span>
                  </label>
                  {stream?.auth && (
                    <>
                      <code className="code mono">{stream.code}</code>
                      <button className="link" onClick={() => void setAuth(true, true)}>{t("换一个")}</button>
                    </>
                  )}
                  <div className="spacer" />
                  <button className="icon-btn" disabled={!baseUrl} onClick={() => setShowQr(true)}>{t("二维码")}</button>
                </div>
              </div>

              <div className="auto-row">
                <label className="check">
                  <input
                    type="checkbox"
                    checked={!!stream?.autoShare}
                    onChange={(e) => void setAutoShare(e.target.checked)}
                  />
                  <span>{t("接收完成后自动加入串流")}</span>
                </label>
              </div>

              <div className="stream-actions">
                <button
                  className="btn sm"
                  disabled={staged.length === 0}
                  onClick={() => void sharePaths(staged.map((x) => x.path))}
                >
                  {t("分享待发送")}
                </button>
                <button
                  className="btn sm"
                  disabled={!info?.recvDir}
                  onClick={() => void sharePaths([info!.recvDir])}
                >
                  {t("分享接收目录")}
                </button>
              </div>

              <div className="shares">
                {shareList.length === 0 && <div className="empty">{t("还没有分享任何文件")}</div>}
                {shareList.map((sh) => (
                  <div key={sh.id} className="share">
                    <span className={`sd${sh.media ? " media" : ""}`}>{sh.media ? t("播放") : t("文件")}</span>
                    <div className="share-body">
                      <div className="share-name" title={sh.path}>{sh.name}</div>
                      <div className="share-meta mono">{fmtSize(sh.size)}</div>
                    </div>
                    <button
                      className="icon-btn"
                      title={t("复制链接")}
                      onClick={() => void copy(`${baseUrl}/f/${sh.id}${codeQuery}`)}
                    >
                      {t("复制")}
                    </button>
                    <button
                      className="icon-btn"
                      title={t("移除")}
                      aria-label={t("移除")}
                      onClick={() => void removeShare(sh.id)}
                    >
                      <CloseIcon size={10} />
                    </button>
                  </div>
                ))}
              </div>
            </div>
          )}
        </aside>
      </div>

      <footer className="statusbar">
        {renaming ? (
          <input
            className="search name-input"
            autoFocus
            value={draftName}
            onChange={(e) => setDraftName(e.target.value)}
            onBlur={() => void saveName()}
            onKeyDown={(e) => {
              if (e.key === "Enter") void saveName();
              if (e.key === "Escape") setRenaming(false);
            }}
          />
        ) : (
          <button
            className="self-name mono"
            title={t("点击改名")}
            onClick={() => {
              setDraftName(info?.name ?? "");
              setRenaming(true);
            }}
          >
            {info ? t("本机：{name}", { name: info.name }) : "—"}
            {info && <> · {t("端口 {port}", { port: info.port })}</>}
          </button>
        )}
        <div className="spacer" />
        <button className="toggle" onClick={() => void chooseRecv()} title={t("选择接收目录")}>
          <i />
          <span className="ellipsis">{t("接收目录")}: {info?.recvDir ?? t("未选择")}</span>
        </button>
        <button className="toggle" onClick={() => void openFolder()}>{t("打开")}</button>
      </footer>

      {showQr && entryUrl && <QrModal value={entryUrl} onClose={() => setShowQr(false)} />}

      {toast && (
        <div className="toast-wrap">
          <div className={`toast${toast.kind === "bad" ? " bad" : ""}`}>
            <b>{toast.kind === "bad" ? t("失败") : t("完成")}</b>
            {toast.text}
          </div>
        </div>
      )}
    </div>
  );
}
