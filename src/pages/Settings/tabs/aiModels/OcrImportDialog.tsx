import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { open as openFiles } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { ExternalLink, FolderOpen } from "lucide-react";
import { ConfirmDialog } from "../../../../components/ConfirmDialog/ConfirmDialog";
import { api } from "../../../../api/hindsight";
import { localizeAiError } from "../../../../lib/aiErrors";
import { logError } from "../../../../lib/logger";
import { ocrFileLabel } from "./ocrFiles";
import s from "./aiModels.module.css";

interface OcrImportDialogProps {
  /** Download addresses of the files that are still missing. */
  urls: string[];
  /** Called after every import, also one that found only some of the files. */
  onImported: () => Promise<void>;
  onClose: () => void;
}

/** Lists the files to download in the browser, then installs the ones the user picks. */
export function OcrImportDialog({ urls, onImported, onClose }: OcrImportDialogProps) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const running = useRef(false);

  const pickAndImport = async () => {
    // No type filter: a browser may save a .nupkg file as .zip
    const picked = await openFiles({
      multiple: true,
      title: t("settings.aiModels.ocr.importTitle"),
    }).catch((e: unknown) => {
      logError("ocr.import.dialog", e);
      return null;
    });
    if (!picked) return;
    setError(null);
    try {
      await api.importOcrFiles(picked);
      await onImported();
      onClose();
    } catch (e) {
      setError(localizeAiError(String(e)));
      await onImported();
    }
  };

  const onPick = async () => {
    // Enter calls this twice: once from the dialog, once as a click on the focused button
    if (running.current) return;
    running.current = true;
    setBusy(true);
    await pickAndImport();
    setBusy(false);
    running.current = false;
  };

  return (
    <ConfirmDialog
      open
      title={t("settings.aiModels.ocr.importTitle")}
      message={
        <div className={s.importBody}>
          <p>{t("settings.aiModels.ocr.importDesc")}</p>
          <ul className={s.importList}>
            {urls.map((url) => (
              <li key={url}>
                <button
                  type="button"
                  className={s.importLink}
                  title={url}
                  onClick={() => void openUrl(url).catch((e) => logError("ocr.import.openUrl", e))}
                  // The dialog takes Enter anywhere as "Choose files"
                  onKeyDown={(e) => {
                    if (e.key === "Enter") e.stopPropagation();
                  }}
                >
                  <ExternalLink aria-hidden />
                  <span>{ocrFileLabel(url)}</span>
                </button>
              </li>
            ))}
          </ul>
          {/* A browser shows the dictionary as a page of text instead of downloading it */}
          {urls.some((url) => url.endsWith(".txt")) ? (
            <p className={s.importHint}>{t("settings.aiModels.ocr.importTextHint")}</p>
          ) : null}
          {error ? (
            <p className={s.importError} role="alert">
              {error}
            </p>
          ) : null}
        </div>
      }
      confirmLabel={t("settings.aiModels.ocr.importPick")}
      confirmIcon={FolderOpen}
      busy={busy}
      onConfirm={() => void onPick()}
      onCancel={onClose}
    />
  );
}
