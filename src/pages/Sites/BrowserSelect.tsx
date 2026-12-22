import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { ChevronDown, Globe } from "lucide-react";
import type { SiteBrowser } from "../../api/hindsight";
import { AppIcon } from "../../components/AppIcon/AppIcon";
import menuStyles from "../Apps/AppsFilterBar.module.css";
import styles from "./BrowserSelect.module.css";

/** The choice for the settings that all browsers share. Same as the backend's `ALL_BROWSERS`. */
export const ALL_BROWSERS = "";

interface BrowserSelectProps {
  browsers: SiteBrowser[];
  /** App group id of the picked browser, or `ALL_BROWSERS` */
  value: string;
  onChange: (browser: string) => void;
}

/** Picks whose settings the website tab shows: those for all browsers, or one browser's own. */
export function BrowserSelect({ browsers, value, onChange }: BrowserSelectProps) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const [menuPos, setMenuPos] = useState<{ top: number; left: number; minWidth: number } | null>(
    null,
  );

  useLayoutEffect(() => {
    if (!open || !triggerRef.current) return;
    const tr = triggerRef.current.getBoundingClientRect();
    setMenuPos({ top: tr.bottom + 6, left: tr.left, minWidth: tr.width });
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node;
      if (triggerRef.current?.contains(target) || menuRef.current?.contains(target)) return;
      setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  const options = [
    {
      id: ALL_BROWSERS,
      label: t("categories.sites.allBrowsers"),
      icon: <Globe size={14} strokeWidth={2} aria-hidden />,
    },
    ...browsers.map((b) => ({
      id: b.id,
      label: b.name,
      icon: <AppIcon processName={b.iconProcess} fallbackColor="var(--text-faint)" size={14} />,
    })),
  ];
  const current = options.find((option) => option.id === value) ?? options[0];

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        className={`${menuStyles.trigger} ${styles.trigger} ${
          value !== ALL_BROWSERS ? menuStyles.triggerActive : ""
        }`}
        onClick={() => setOpen((v) => !v)}
        aria-expanded={open}
        aria-haspopup="true"
        aria-label={`${t("categories.sites.browsersAria")}: ${current.label}`}
        title={t("categories.sites.browsersAria")}
      >
        {current.icon}
        <span className={styles.label}>{current.label}</span>
        <ChevronDown size={14} strokeWidth={2} className={menuStyles.triggerChevron} />
      </button>

      {open &&
        createPortal(
          <div
            ref={menuRef}
            className={menuStyles.sortMenu}
            style={menuPos ?? { visibility: "hidden" }}
          >
            {options.map((option) => (
              <button
                key={option.id}
                type="button"
                // Without it, the name of the icon is read out too
                aria-label={option.label}
                className={`${menuStyles.sortItem} ${styles.item} ${
                  option.id === value ? menuStyles.sortItemActive : ""
                }`}
                onClick={() => {
                  onChange(option.id);
                  setOpen(false);
                }}
              >
                {option.icon}
                <span className={styles.label}>{option.label}</span>
              </button>
            ))}
          </div>,
          document.body,
        )}
    </>
  );
}
