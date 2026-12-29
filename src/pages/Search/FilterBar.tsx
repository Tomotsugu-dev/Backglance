import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import {
  CalendarDays,
  Check,
  ChevronDown,
  Clock,
  LayoutGrid,
  Tags,
  X,
  type LucideIcon,
} from "lucide-react";
import type { DayRange } from "../../api/hindsight";
import { AppIcon } from "../../components/AppIcon/AppIcon";
import { PeriodNav } from "../../components/PeriodNav/PeriodNav";
import { resolveCategoryIcon } from "../../config/categoryIcons";
import { usePicker } from "../../hooks/usePicker";
import { useCategories } from "../../state/categories";
import { displayAppName } from "../../utils/displayName";
import { useDurationFormatter } from "../../utils/duration";
import {
  HOUR_PRESETS,
  NO_PICKS,
  RANGE_PRESETS,
  hoursLabel,
  isFiltered,
  lastDays,
  parseDay,
  shiftDay,
  type AppOption,
  type Picks,
} from "./browse";
import styles from "./FilterBar.module.css";

interface FilterBarProps {
  /** The day or days to look at. It comes first in the row. */
  date: ReactNode;
  picks: Picks;
  onPicks: (picks: Picks) => void;
  /** The apps the user can pick, the ones picked included. */
  apps: AppOption[];
  /** The category ids the user can pick, the ones picked included. */
  categoryIds: string[];
  /** At the right end of the row. */
  end?: ReactNode;
}

/** "11月25日周三" in the language of the page. */
function useDayLabel(): (day: string) => string {
  const { i18n } = useTranslation();
  const fmt = new Intl.DateTimeFormat(i18n.language, {
    month: "short",
    day: "numeric",
    weekday: "short",
  });
  return (day) => fmt.format(parseDay(day));
}

/** ‹ day ›, for browsing one day. */
export function DayNav({
  day,
  today,
  onDay,
}: {
  day: string;
  today: string;
  onDay: (day: string) => void;
}) {
  const { t } = useTranslation();
  const dayLabel = useDayLabel();
  return (
    <PeriodNav
      groupLabel={t("search.browse.day")}
      prevLabel={t("today.dayNav.prev")}
      nextLabel={t("today.dayNav.next")}
      currentTitle={t("today.dayNav.backToToday")}
      label={dayLabel(day)}
      isCurrent={day >= today}
      canNext={day < today}
      onPrev={() => onDay(shiftDay(day, -1))}
      onNext={() => onDay(shiftDay(day, 1))}
      onCurrent={() => onDay(today)}
    />
  );
}

/** The app that browsing one day shows alone. null is every app. */
export function AppMenu({
  apps,
  picked,
  onPick,
}: {
  /** The apps of the day, the longest used first. */
  apps: AppOption[];
  picked: AppOption | null;
  onPick: (app: AppOption | null) => void;
}) {
  const { t } = useTranslation();
  // An app that was not used on this day stays in the menu while it is picked
  const listed = !picked || apps.some((a) => a.appId === picked.appId) ? apps : [...apps, picked];
  return (
    <FilterMenu
      icon={LayoutGrid}
      title={t("search.browse.apps")}
      label={picked ? displayAppName(picked.appName) : t("search.browse.allApps")}
      active={picked !== null}
      clearLabel={t("search.browse.showAllApps")}
      onClear={() => onPick(null)}
    >
      {(close) =>
        [null, ...listed].map((app) => (
          <MenuItem
            key={app?.appId ?? ""}
            role="menuitemradio"
            checked={(picked?.appId ?? null) === (app?.appId ?? null)}
            lead={
              app ? (
                <AppIcon processName={app.appProcess} fallbackColor="#8a8f98" size={14} />
              ) : (
                <LayoutGrid className={styles.itemIcon} strokeWidth={2} aria-hidden />
              )
            }
            label={app ? displayAppName(app.appName) : t("search.browse.allApps")}
            onClick={() => {
              close();
              onPick(app);
            }}
          />
        ))
      }
    </FilterMenu>
  );
}

/** The days a keyword search looks in. null is every day. */
export function RangeMenu({
  range,
  today,
  onRange,
}: {
  range: DayRange | null;
  today: string;
  onRange: (range: DayRange | null) => void;
}) {
  const { t } = useTranslation();
  const dayLabel = useDayLabel();
  const same = (r: DayRange) => range?.from === r.from && range.to === r.to;
  const preset = RANGE_PRESETS.find((p) => same(lastDays(p.days, today)));
  const label = !range
    ? t("search.range.all")
    : preset
      ? t(`search.range.${preset.id}`)
      : range.from === range.to
        ? dayLabel(range.from)
        : `${dayLabel(range.from)} – ${dayLabel(range.to)}`;

  return (
    <FilterMenu
      icon={CalendarDays}
      title={t("search.range.title")}
      label={label}
      active={range !== null}
      clearLabel={t("search.range.clear")}
      onClear={() => onRange(null)}
    >
      {(close) => (
        <>
          <MenuItem
            role="menuitemradio"
            checked={range === null}
            label={t("search.range.all")}
            onClick={() => {
              close();
              onRange(null);
            }}
          />
          {RANGE_PRESETS.map((p) => (
            <MenuItem
              key={p.id}
              role="menuitemradio"
              checked={preset?.id === p.id}
              label={t(`search.range.${p.id}`)}
              onClick={() => {
                close();
                onRange(lastDays(p.days, today));
              }}
            />
          ))}
        </>
      )}
    </FilterMenu>
  );
}

/** The row under the search box: the date, the hours, the apps and the categories. */
export function FilterBar({ date, picks, onPicks, apps, categoryIds, end }: FilterBarProps) {
  const { t } = useTranslation();
  const { getCategory } = useCategories();
  const fmtMin = useDurationFormatter();
  const sep = t("search.browse.listSep");

  const appName = (id: string) => displayAppName(apps.find((a) => a.appId === id)?.appName ?? id);
  const catName = (id: string) => getCategory(id)?.name ?? id;
  const toggle = (list: string[], id: string) =>
    list.includes(id) ? list.filter((x) => x !== id) : [...list, id];

  return (
    <div className={styles.bar}>
      {date}

      <FilterMenu
        icon={Clock}
        title={t("search.browse.clock")}
        label={picks.hours ? hoursLabel(picks.hours) : t("search.browse.allDay")}
        active={picks.hours !== null}
        clearLabel={t("search.browse.clearClock")}
        onClear={() => onPicks({ ...picks, hours: null })}
      >
        {(close) => (
          <>
            <MenuItem
              role="menuitemradio"
              checked={picks.hours === null}
              label={t("search.browse.allDay")}
              onClick={() => {
                close();
                onPicks({ ...picks, hours: null });
              }}
            />
            {HOUR_PRESETS.map((p) => (
              <MenuItem
                key={p.id}
                role="menuitemradio"
                checked={picks.hours?.from === p.hours.from && picks.hours.to === p.hours.to}
                label={t(`search.browse.presets.${p.id}`)}
                detail={hoursLabel(p.hours)}
                onClick={() => {
                  close();
                  onPicks({ ...picks, hours: { ...p.hours } });
                }}
              />
            ))}
          </>
        )}
      </FilterMenu>

      <FilterMenu
        icon={LayoutGrid}
        title={t("search.browse.apps")}
        label={
          picks.apps.length > 0
            ? t("search.browse.picked", {
                what: t("search.browse.apps"),
                names: picks.apps.map(appName).join(sep),
              })
            : t("search.browse.apps")
        }
        active={picks.apps.length > 0}
        clearLabel={t("search.browse.clearApps")}
        onClear={() => onPicks({ ...picks, apps: [] })}
      >
        {() =>
          apps.length === 0 ? (
            <p className={styles.note}>{t("search.browse.noRecords")}</p>
          ) : (
            apps.map((a) => (
              <MenuItem
                key={a.appId}
                role="menuitemcheckbox"
                checked={picks.apps.includes(a.appId)}
                lead={<AppIcon processName={a.appProcess} fallbackColor="#8a8f98" size={14} />}
                label={displayAppName(a.appName)}
                detail={a.minutes > 0 ? fmtMin(Math.round(a.minutes)) : undefined}
                onClick={() => onPicks({ ...picks, apps: toggle(picks.apps, a.appId) })}
              />
            ))
          )
        }
      </FilterMenu>

      <FilterMenu
        icon={Tags}
        title={t("search.browse.categories")}
        label={
          picks.categories.length > 0
            ? t("search.browse.picked", {
                what: t("search.browse.categories"),
                names: picks.categories.map(catName).join(sep),
              })
            : t("search.browse.categories")
        }
        active={picks.categories.length > 0}
        clearLabel={t("search.browse.clearCategories")}
        onClear={() => onPicks({ ...picks, categories: [] })}
      >
        {() =>
          categoryIds.length === 0 ? (
            <p className={styles.note}>{t("search.browse.noRecords")}</p>
          ) : (
            categoryIds.map((id) => {
              const c = getCategory(id);
              const Icon = resolveCategoryIcon(c?.icon);
              return (
                <MenuItem
                  key={id}
                  role="menuitemcheckbox"
                  checked={picks.categories.includes(id)}
                  lead={
                    <Icon
                      className={styles.itemIcon}
                      style={{ color: c?.color }}
                      strokeWidth={2}
                      aria-hidden
                    />
                  }
                  label={catName(id)}
                  onClick={() => onPicks({ ...picks, categories: toggle(picks.categories, id) })}
                />
              );
            })
          )
        }
      </FilterMenu>

      {isFiltered(picks) && (
        <button type="button" className={styles.clearAll} onClick={() => onPicks(NO_PICKS)}>
          {t("search.browse.clearAll")}
        </button>
      )}

      <div className={styles.end}>{end}</div>
    </div>
  );
}

/** A chip that opens a menu. While it filters, an ✕ next to it clears it. */
function FilterMenu({
  icon: Icon,
  title,
  label,
  active,
  clearLabel,
  onClear,
  children,
}: {
  icon: LucideIcon;
  title: string;
  label: string;
  active: boolean;
  clearLabel: string;
  onClear: () => void;
  children: (close: () => void) => ReactNode;
}) {
  const { open, wrapRef, toggle, close } = usePicker();
  return (
    <div className={`${styles.chip} ${active ? styles.chipActive : ""}`} ref={wrapRef}>
      <button
        type="button"
        className={styles.chipBtn}
        onClick={toggle}
        aria-haspopup="menu"
        aria-expanded={open}
        title={label}
      >
        <Icon className={styles.chipIcon} strokeWidth={2} aria-hidden />
        <span className={styles.chipLabel}>{label}</span>
        {active ? null : <ChevronDown className={styles.chev} aria-hidden />}
      </button>
      {active ? (
        <button
          type="button"
          className={styles.chipClear}
          onClick={onClear}
          aria-label={clearLabel}
          title={clearLabel}
        >
          <X strokeWidth={2.25} aria-hidden />
        </button>
      ) : null}
      {open ? (
        <div className={styles.menu} role="menu" aria-label={title}>
          <p className={styles.heading}>{title}</p>
          {children(close)}
        </div>
      ) : null}
    </div>
  );
}

function MenuItem({
  role,
  checked,
  lead,
  label,
  detail,
  onClick,
}: {
  role: "menuitemradio" | "menuitemcheckbox";
  checked: boolean;
  lead?: ReactNode;
  label: string;
  detail?: string;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      role={role}
      aria-checked={checked}
      className={`${styles.item} ${checked ? styles.itemChecked : ""}`}
      onClick={onClick}
    >
      {lead}
      <span className={styles.itemLabel}>{label}</span>
      {detail ? <span className={styles.itemDetail}>{detail}</span> : null}
      <Check
        strokeWidth={2.25}
        className={`${styles.itemCheck} ${checked ? "" : styles.hidden}`}
        aria-hidden
      />
    </button>
  );
}
