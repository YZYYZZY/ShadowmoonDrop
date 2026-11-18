import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";
import { PreferenceControls, useI18n } from "./lib/i18n";
import { fmtSize, isShell, progressPct } from "./lib/format";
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
  const [transfers, setTransfers] = useState<Transfer[]>([]);
  const [progress, setProgress] = useState<Progress | null>(null);
  const [accept, setAccept] = useState(true);
  const [dragOver, setDragOver] = useState(false);
  const [toast, setToast] = useState<Toast>(null);

  useEffect(() => {
    if (!toast) return;
    const id = window.setTimeout(() => setToast(null), 2800);
    return () => window.clearTimeout(id);
  }, [toast]);

  const notify = useCallback((kind: "ok" | "bad", text: string) => setToast({ kind, text }), []);

  /* ---- 本机信息与设备轮询 ---- */
  useEffect(() => {
    if (!isShell()) return;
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
          </div>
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
            <span className="label">{t("传输")}</span>
            <div className="spacer" />
            {transfers.length > 0 && (
              <button className="link" onClick={() => setTransfers([])}>{t("全部清空")}</button>
            )}
          </div>

          {progress && (
            <div className={`xfer busy ${progress.dir}`}>
              <div className="xfer-ico">
                {progress.dir === "send" ? <SendIcon /> : <ReceiveIcon />}
              </div>
              <div className="xfer-body">
                <div className="xfer-title">
                  {progress.dir === "send" ? t("发送给 {name}", { name: progress.peer }) : t("接收自 {name}", { name: progress.peer })}
                </div>
                <div className="bar">
                  <i style={progress.total ? { width: `${pct}%` } : undefined} />
                </div>
                <div className="xfer-meta mono">
                  <b>{progress.total ? `${pct}%` : "—"}</b>
                  <span>{fmtSize(progress.bytes)}{speed > 0 ? `/s` : ""}</span>
                  <span className="ellipsis">{progress.name}</span>
                </div>
              </div>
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
        </aside>
      </div>

      <footer className="statusbar">
        <span className="mono">
          {info ? t("本机：{name}", { name: info.name }) : "—"}
          {info && ` · ${t("端口 {port}", { port: info.port })}`}
        </span>
        <div className="spacer" />
        <button className="toggle" onClick={() => void chooseRecv()} title={t("选择接收目录")}>
          <i />
          <span className="ellipsis">{t("接收目录")}: {info?.recvDir ?? t("未选择")}</span>
        </button>
        <button className="toggle" onClick={() => void openFolder()}>{t("打开")}</button>
      </footer>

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
