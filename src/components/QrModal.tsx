import { useMemo } from "react";
import qrcode from "qrcode-generator";
import { useI18n } from "../lib/i18n";
import { CloseIcon } from "./icons";

export default function QrModal({ value, onClose }: { value: string; onClose: () => void }) {
  const { t } = useI18n();
  const svg = useMemo(() => {
    try {
      const qr = qrcode(0, "M");
      qr.addData(value);
      qr.make();
      return qr.createSvgTag({ cellSize: 5, margin: 2, scalable: true });
    } catch {
      return "";
    }
  }, [value]);

  return (
    <div className="qr-back" onClick={onClose} role="presentation">
      <div className="qr-card" onClick={(e) => e.stopPropagation()}>
        <div className="qr-head">
          <span>{t("手机扫码打开")}</span>
          <button className="icon-btn" onClick={onClose} aria-label={t("关闭")}>
            <CloseIcon />
          </button>
        </div>
        <div className="qr-img" dangerouslySetInnerHTML={{ __html: svg }} />
        <div className="qr-url mono">{value}</div>
        <div className="qr-hint">{t("手机连同一个 Wi-Fi 后扫码即可")}</div>
      </div>
    </div>
  );
}
