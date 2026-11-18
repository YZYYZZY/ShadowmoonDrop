import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import {
  BACKEND_EN,
  COMMON_EN,
  getPrefs,
  localeTag,
  setLocale,
  setTheme,
  subscribe,
  translate,
  translateDynamic,
  type Dict,
  type ThemeMode,
  type Vars,
} from "../../../../packages/i18n/prefs";

/** Drop 专属文案：key 为中文原文，value 为英文。 */
const DROP_EN: Dict = {
  // 顶栏与状态
  "拖拽即发送，局域网直传": "Drag to send over LAN",
  "本机：{name}": "This device: {name}",
  "端口 {port}": "port {port}",
  "接收中": "Receiving",
  "暂停接收": "Pause receiving",
  "恢复接收": "Resume receiving",

  // 待发送区
  "把文件或文件夹拖进窗口": "Drop files or folders here",
  "同一 Wi-Fi 下的设备会自动出现，无需配对": "Devices on the same Wi-Fi show up automatically",
  "待发送": "Ready",
  "{n} 个文件 · {size}": "{n} files · {size}",
  "清空": "Clear",
  "选择文件": "Choose files",
  "选择文件夹": "Choose folder",
  "移除": "Remove",

  // 设备
  "附近设备": "Nearby devices",
  "正在搜索附近设备…": "Looking for devices…",
  "同一 Wi-Fi 下运行 Drop 的设备会自动出现": "Any device running Drop on this Wi-Fi appears here",
  "发送到这台": "Send to this device",
  "发送": "Send",
  "在线": "online",
  "没有可发送的文件": "Nothing to send",
  "设备已离线": "Device went offline",
  "发送失败：{msg}": "Send failed: {msg}",
  "已发送 {n} 个文件 · {size}": "Sent {n} files · {size}",

  // 传输记录
  "传输": "Transfers",
  "暂无传输": "No transfers yet",
  "发送中": "Sending",
  "已完成": "Done",
  "失败": "Failed",
  "发送给 {name}": "To {name}",
  "接收自 {name}": "From {name}",
  "已接收 {n} 个文件 · {size}": "Received {n} files · {size}",
  "打开目录": "Open folder",
  "全部清空": "Clear all",

  // 接收设置
  "接收目录": "Save to",
  "更改": "Change",
  "打开": "Open",
  "未选择": "Not set",
  "选择接收目录": "Choose receive folder",
  "目录不可用：{msg}": "Folder unavailable: {msg}",
  "窗口操作失败：{msg}": "Window action failed: {msg}",
  "预览模式：拖放与传输需要桌面外壳": "Preview mode: drag & transfer need the desktop shell",
  "完成": "Done",
  "关闭": "Close",
  "点击改名": "Click to rename",
  "设备名已更新": "Device name updated",
  "手机连同一个 Wi-Fi 后扫码即可": "Same Wi-Fi, then scan",
  "手机扫码打开": "Scan to open",
  "接收完成后自动加入串流": "Auto-share received files",
  "二维码": "QR code",
  "换一个": "New code",
  "需要访问码": "Require access code",
  "串流服务未启动": "Stream server not running",
  "地址或端口无效": "Invalid address or port",
  "已加入串流": "Added to stream",
  "复制失败": "Copy failed",
  "已复制": "Copied",
  "取消": "Cancel",
  "添加": "Add",
  "端口": "Port",
  "对方 IP": "Peer IP",
  "手动添加": "Add manually",
  "文件": "FILE",
  "播放": "PLAY",
  "还没有分享任何文件": "Nothing shared yet",
  "分享接收目录": "Share inbox",
  "分享待发送": "Share staged",
  "手机连同一个 Wi-Fi，用浏览器打开就能播放或下载": "Same Wi-Fi on your phone — open in a browser to play or download",
  "复制链接": "Copy link",
  "复制": "Copy",
  "局域网地址": "LAN address",
  "串流": "Stream",
};

const EN: Dict = { ...COMMON_EN, ...DROP_EN };

export function useI18n() {
  const prefs = useSyncExternalStore(subscribe, getPrefs, getPrefs);
  const t = useCallback((zh: string, vars?: Vars) => translate(zh, vars, prefs.locale, EN), [prefs.locale]);
  const td = useCallback((text: string) => translateDynamic(text, prefs.locale, BACKEND_EN), [prefs.locale]);
  return { ...prefs, t, td, tag: localeTag(prefs.locale) };
}

/* ---------------- 偏好控件 ---------------- */

const NEXT_THEME: Record<ThemeMode, ThemeMode> = {
  dark: "light",
  light: "system",
  system: "dark",
};

function MoonIcon() {
  return (
    <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round">
      <path d="M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5Z" />
    </svg>
  );
}

function SunIcon() {
  return (
    <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round">
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />
    </svg>
  );
}

function SystemIcon() {
  return (
    <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round">
      <rect x="3" y="4" width="18" height="13" rx="1" />
      <path d="M8 21h8M12 17v4" />
    </svg>
  );
}

function SlidersIcon() {
  return (
    <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round">
      <path d="M4 7h9M17 7h3M4 17h3M11 17h9" />
      <circle cx="15" cy="7" r="2" />
      <circle cx="9" cy="17" r="2" />
    </svg>
  );
}

export function PreferencePanel({ variant = "inline" }: { variant?: "inline" | "popover" }) {
  const { theme, locale, t } = useI18n();
  const themes: ThemeMode[] = ["dark", "light", "system"];
  return (
    <div className={variant === "popover" ? "pref-pop" : "pref-inline"}>
      <div className="pref-section">
        <span className="grow">{t("外观")}</span>
        <div className="pref-seg">
          {themes.map((m) => (
            <button key={m} className={theme === m ? "on" : ""} onClick={() => setTheme(m)}>
              {m === "dark" ? t("黑夜") : m === "light" ? t("白昼") : t("跟随系统")}
            </button>
          ))}
        </div>
      </div>
      <div className="pref-section">
        <span className="grow">{t("语言")}</span>
        <div className="pref-seg">
          <button className={locale === "zh" ? "on" : ""} onClick={() => setLocale("zh")}>中文</button>
          <button className={locale === "en" ? "on" : ""} onClick={() => setLocale("en")}>English</button>
        </div>
      </div>
    </div>
  );
}

export function PreferenceControls() {
  const { theme, locale, t } = useI18n();
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [open]);

  const label = theme === "dark" ? t("外观：黑夜") : theme === "light" ? t("外观：白昼") : t("外观：跟随系统");

  return (
    <div className="pref-group" ref={ref}>
      <button className="pref-btn" title={label} aria-label={label} onClick={() => setTheme(NEXT_THEME[theme])}>
        {theme === "dark" ? <MoonIcon /> : theme === "light" ? <SunIcon /> : <SystemIcon />}
      </button>
      <button
        className="pref-btn mono"
        title={t("切换语言")}
        aria-label={t("切换语言")}
        onClick={() => setLocale(locale === "zh" ? "en" : "zh")}
      >
        {locale === "zh" ? "中" : "EN"}
      </button>
      <button className="pref-btn" title={t("外观")} aria-label={t("外观")} onClick={() => setOpen((v) => !v)}>
        <SlidersIcon />
      </button>
      {open && <PreferencePanel variant="popover" />}
    </div>
  );
}
