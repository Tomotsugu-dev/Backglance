import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Check, Copy, KeyRound, Lock, LockOpen, TriangleAlert } from "lucide-react";
import { api, type EncryptionStatus } from "../../api/hindsight";
import { Button } from "../../components/Button/Button";
import { Checkbox } from "../../components/Checkbox/Checkbox";
import { ConfirmDialog } from "../../components/ConfirmDialog/ConfirmDialog";
import { TextInput } from "../../components/TextInput/TextInput";
import { logError } from "../../lib/logger";
import styles from "./SyncEncryption.module.css";
import { cleanPassphrase, MIN_PASSPHRASE_CHARS, passphraseProblem } from "./syncPassphrase";

/** 后端报口令太短时带这个码，换成 `tooShort` 这句；其余错误原样显示。 */
function errorText(e: unknown, tooShort: string): string {
  const text = e instanceof Error ? e.message : String(e);
  return text.includes("[SYNC_PASSPHRASE_TOO_SHORT]") ? tooShort : text;
}

type Dialog = "enable" | "change" | "disable" | null;

/**
 * 设备页「端到端加密」一栏：本机开没开、重传进度、解不开的提示，以及开启、更换口令、关闭三个操作。
 * 只管本机，不影响其他设备的加密设置。
 */
export function SyncEncryption({
  status,
  onChanged,
}: {
  status: EncryptionStatus;
  onChanged: () => void;
}) {
  const { t } = useTranslation();
  const tooShort = t("devices.cloud.encryption.passphrase.tooShort", { min: MIN_PASSPHRASE_CHARS });
  const [dialog, setDialog] = useState<Dialog>(null);
  const [disableBusy, setDisableBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const state = status.keyUnreadable ? "keyUnreadable" : status.enabled ? "on" : "off";

  const onDisable = async () => {
    setDisableBusy(true);
    setError(null);
    try {
      await api.disableSyncEncryption();
      setDialog(null);
      onChanged();
    } catch (e) {
      setDialog(null);
      setError(errorText(e, tooShort));
    } finally {
      setDisableBusy(false);
    }
  };

  return (
    <div className={styles.block}>
      <div className={styles.header}>
        {state === "off" ? (
          <LockOpen size={14} strokeWidth={1.9} className={styles.headerIcon} aria-hidden />
        ) : (
          <Lock size={14} strokeWidth={1.9} className={styles.headerIconOn} aria-hidden />
        )}
        <span className={styles.title}>{t("devices.cloud.encryption.title")}</span>
        <span className={`${styles.pill} ${styles[`pill_${state}`]}`}>
          {t(`devices.cloud.encryption.state.${state}`)}
        </span>
      </div>
      <p className={styles.desc}>{t(`devices.cloud.encryption.desc.${state}`)}</p>

      {status.hasUnreadableCiphertext && !status.keyUnreadable && (
        <div className={styles.hint}>
          <TriangleAlert size={14} strokeWidth={2} className={styles.hintIcon} aria-hidden />
          <span>
            {status.enabled
              ? t("devices.cloud.encryption.hint.otherPassphrase")
              : t("devices.cloud.encryption.hint.peerEncrypted")}
          </span>
        </div>
      )}

      {status.reupload && (
        <div className={styles.progress}>
          <span className={styles.progressText}>
            {t("devices.cloud.encryption.reupload", {
              done: status.reupload.done,
              total: status.reupload.total,
            })}
          </span>
          <div className={styles.progressTrack}>
            <div
              className={styles.progressBar}
              style={{
                width: `${Math.min(100, (status.reupload.done / Math.max(1, status.reupload.total)) * 100)}%`,
              }}
            />
          </div>
        </div>
      )}

      {state === "keyUnreadable" ? (
        <RestoreForm onRestored={onChanged} onDisable={() => setDialog("disable")} />
      ) : (
        <div className={styles.actions}>
          {state === "off" ? (
            <Button size="sm" variant="solid" icon={Lock} onClick={() => setDialog("enable")}>
              {t("devices.cloud.encryption.actions.enable")}
            </Button>
          ) : (
            <>
              <Button size="sm" icon={KeyRound} onClick={() => setDialog("change")}>
                {t("devices.cloud.encryption.actions.change")}
              </Button>
              <Button
                size="sm"
                tone="danger"
                quiet
                icon={LockOpen}
                onClick={() => setDialog("disable")}
              >
                {t("devices.cloud.encryption.actions.disable")}
              </Button>
            </>
          )}
        </div>
      )}

      {error && <div className={styles.error}>{error}</div>}

      {(dialog === "enable" || dialog === "change") && (
        <PassphraseDialog
          kind={dialog}
          onDone={() => {
            setDialog(null);
            onChanged();
          }}
          onCancel={() => setDialog(null)}
        />
      )}
      <ConfirmDialog
        open={dialog === "disable"}
        title={t("devices.cloud.encryption.disableDialog.title")}
        message={[
          t("devices.cloud.encryption.disableDialog.body"),
          t("devices.cloud.encryption.disableDialog.shared"),
          t("devices.cloud.encryption.disableDialog.others"),
        ].join("\n\n")}
        variant="danger"
        confirmLabel={t("devices.cloud.encryption.actions.disable")}
        busy={disableBusy}
        onConfirm={() => void onDisable()}
        onCancel={() => setDialog(null)}
      />
    </div>
  );
}

/**
 * 开启加密、更换口令的弹窗。默认给一段生成的随机口令；也可以填其他设备在用的口令，或自己设一个。
 * 开启时提醒先把所有设备升级：旧版本读到加密数据会卡住、反复重下。
 */
function PassphraseDialog({
  kind,
  onDone,
  onCancel,
}: {
  kind: "enable" | "change";
  onDone: () => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation();
  const tooShort = t("devices.cloud.encryption.passphrase.tooShort", { min: MIN_PASSPHRASE_CHARS });
  const [generated, setGenerated] = useState<string | null>(null);
  const [custom, setCustom] = useState(false);
  const [value, setValue] = useState("");
  const [again, setAgain] = useState("");
  const [saved, setSaved] = useState(false);
  const [copied, setCopied] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api
      .newSyncPassphrase()
      .then(setGenerated)
      .catch((e: unknown) => setError(e instanceof Error ? e.message : String(e)));
  }, []);

  const problem = custom ? passphraseProblem(value, again) : null;
  // 只在填过以后才提示，刚打开时不报红
  const shownProblem = custom && value !== "" ? problem : null;
  const passphrase = custom ? value : generated;
  const ready = !!passphrase && problem === null && saved;

  const onCopy = async () => {
    if (!generated) return;
    try {
      await navigator.clipboard.writeText(generated);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    } catch (e) {
      logError("devices.copySyncPassphrase", e);
    }
  };

  const onConfirm = async () => {
    if (!ready || !passphrase) return;
    setBusy(true);
    setError(null);
    try {
      await api.enableSyncEncryption(passphrase);
      onDone();
    } catch (e) {
      setError(errorText(e, tooShort));
    } finally {
      setBusy(false);
    }
  };

  const k = `devices.cloud.encryption.${kind}Dialog`;
  return (
    <ConfirmDialog
      open
      title={t(`${k}.title`)}
      notice={
        kind === "enable" ? (
          <div className={styles.notice}>
            <TriangleAlert size={14} strokeWidth={2} className={styles.hintIcon} aria-hidden />
            <span>{t("devices.cloud.encryption.enableDialog.upgrade")}</span>
          </div>
        ) : null
      }
      message={
        <div className={styles.dialogBody}>
          <p className={styles.dialogText}>{t(`${k}.intro`)}</p>
          {custom ? (
            <div className={styles.fields}>
              <label className={styles.fieldLabel}>
                {t("devices.cloud.encryption.passphrase.custom", { min: MIN_PASSPHRASE_CHARS })}
                <TextInput
                  type="password"
                  value={value}
                  onChange={(e) => setValue(cleanPassphrase(e.target.value))}
                  autoComplete="new-password"
                  className={styles.fieldInput}
                />
              </label>
              <label className={styles.fieldLabel}>
                {t("devices.cloud.encryption.passphrase.again")}
                <TextInput
                  type="password"
                  value={again}
                  onChange={(e) => setAgain(cleanPassphrase(e.target.value))}
                  autoComplete="new-password"
                  className={styles.fieldInput}
                />
              </label>
              {shownProblem && (
                <div className={styles.fieldError}>
                  {t(`devices.cloud.encryption.passphrase.${shownProblem}`, {
                    min: MIN_PASSPHRASE_CHARS,
                  })}
                </div>
              )}
              <button type="button" className={styles.link} onClick={() => setCustom(false)}>
                {t("devices.cloud.encryption.passphrase.useGenerated")}
              </button>
            </div>
          ) : (
            <>
              <div className={styles.codeBox}>
                <code className={styles.code}>{generated ?? "…"}</code>
                <Button
                  size="xs"
                  icon={copied ? Check : Copy}
                  onClick={() => void onCopy()}
                  disabled={!generated}
                >
                  {copied
                    ? t("devices.cloud.encryption.passphrase.copied")
                    : t("devices.cloud.encryption.passphrase.copy")}
                </Button>
              </div>
              <button type="button" className={styles.link} onClick={() => setCustom(true)}>
                {t("devices.cloud.encryption.passphrase.useCustom")}
              </button>
            </>
          )}
          <div className={styles.keep}>{t("devices.cloud.encryption.passphrase.keep")}</div>
          <p className={styles.dialogText}>{t(`${k}.effect`)}</p>
          <Checkbox checked={saved} onChange={(e) => setSaved(e.target.checked)}>
            {t("devices.cloud.encryption.passphrase.saved")}
          </Checkbox>
          {error && <div className={styles.fieldError}>{error}</div>}
        </div>
      }
      confirmLabel={t(`devices.cloud.encryption.actions.${kind}`)}
      confirmDisabled={!ready}
      busy={busy}
      onConfirm={() => void onConfirm()}
      onCancel={onCancel}
    />
  );
}

/** 本机存的密钥打不开时，就地输入口令恢复。用的是开启加密的同一个命令。 */
function RestoreForm({ onRestored, onDisable }: { onRestored: () => void; onDisable: () => void }) {
  const { t } = useTranslation();
  const tooShort = t("devices.cloud.encryption.passphrase.tooShort", { min: MIN_PASSPHRASE_CHARS });
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const onRestore = async () => {
    if ([...value].length < MIN_PASSPHRASE_CHARS) {
      setError(tooShort);
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await api.enableSyncEncryption(value);
      setValue("");
      onRestored();
    } catch (e) {
      setError(errorText(e, tooShort));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      className={styles.restore}
      onSubmit={(e) => {
        e.preventDefault();
        void onRestore();
      }}
    >
      <label className={styles.fieldLabel}>
        {t("devices.cloud.encryption.passphrase.label")}
        <div className={styles.restoreRow}>
          <TextInput
            type="password"
            value={value}
            onChange={(e) => setValue(cleanPassphrase(e.target.value))}
            autoComplete="current-password"
            className={styles.restoreInput}
          />
          <Button size="sm" variant="solid" type="submit" loading={busy}>
            {t("devices.cloud.encryption.actions.restore")}
          </Button>
        </div>
      </label>
      {error && <div className={styles.fieldError}>{error}</div>}
      <div>
        <Button size="sm" tone="danger" quiet icon={LockOpen} onClick={onDisable}>
          {t("devices.cloud.encryption.actions.disable")}
        </Button>
      </div>
    </form>
  );
}
