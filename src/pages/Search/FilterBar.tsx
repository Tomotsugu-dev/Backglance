import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Check, ChevronDown, Clock, LayoutGrid, Tags, X, type LucideIcon } from "lucide-react";
import type { HistoryFilter } from "../../api/hindsight";
import { AppIcon } from "../../components/AppIcon/AppIcon";
import { PeriodNav } from "../../components/PeriodNav/PeriodNav";
import { resolveCategoryIcon } from "../../config/categoryIcons";
import { usePicker } from "../../hooks/usePicker";
import { useCategories } from "../../state/categories";
import { displayAppName } from "../../utils/displayName";
import { useDurationFormatter } from "../../utils/duration";
import {
  CLOCK_PRESETS,
  NO_FILTER,
  hm,
  isFiltered,
  parseDay,
  shiftDay,
  type AppOption,
} from "./browse";
import styles from "./FilterBar.module.css";

interface FilterBarProps {
  /** "YYYY-MM-DD". */
  day: string;
  today: string;
  onDay: (day: string) => void;
  filter: HistoryFilter;
  onFilter: (filter: HistoryFilter) => void;
  /** The apps the user can pick, the ones picked included. */
  apps: AppOption[];
  /** The category ids the user can pick, the ones picked included. */
  categoryIds: string[];
}

/** The row under the search box: the day, the clock, the apps and the categories. */
export function FilterBar({
  day,
  today,
  onDay,
  filter,
  onFilter,
  apps,
  categoryIds,
}: FilterBarProps) {
  const { t, i18n } = useTranslation();
  const { getCategory } = useCategories();
  const fmtMin = useDurationFormatter();
  const sep = t("search.browse.listSep");

  const dayLabel = new Intl.DateTimeFormat(i18n.language, {
    month: "short",
    day: "numeric",
    weekday: "short",
  }).format(parseDay(day));

  const clockLabel = filter.clock
    ? `${hm(filter.clock[0])} – ${hm(filter.clock[1])}`
    : t("search.browse.allDay");

  const appName = (id: string) =>
    displayAppName(apps.find((a) => a.groupId === id)?.displayName ?? id);
  const catName = (id: string) => getCategory(id)?.name ?? id;
  const toggle = (list: string[], id: string) =>
    list.includes(id) ? list.filter((x) => x !== id) : [...list, id];

  return (
    <div className={styles.bar}>
      <PeriodNav
        groupLabel={t("search.browse.day")}
        prevLabel={t("today.dayNav.prev")}
        nextLabel={t("today.dayNav.next")}
        currentTitle={t("today.dayNav.backToToday")}
        label={dayLabel}
        isCurrent={day >= today}
        canNext={day < today}
        onPrev={() => onDay(shiftDay(day, -1))}
        onNext={() => onDay(shiftDay(day, 1))}
        onCurrent={() => onDay(today)}
      />

      <FilterMenu
        icon={Clock}
        title={t("search.browse.clock")}
        label={clockLabel}
        active={filter.clock !== null}
        clearLabel={t("search.browse.clearClock")}
        onClear={() => onFilter({ ...filter, clock: null })}
      >
        {(close) => (
          <>
            <MenuItem
              role="menuitemradio"
              checked={filter.clock === null}
              label={t("search.browse.allDay")}
              onClick={() => {
                close();
                onFilter({ ...filter, clock: null });
              }}
            />
            {CLOCK_PRESETS.map((p) => (
              <MenuItem
                key={p.id}
                role="menuitemradio"
                checked={filter.clock?.[0] === p.clock[0] && filter.clock?.[1] === p.clock[1]}
                label={t(`search.browse.presets.${p.id}`)}
                detail={`${hm(p.clock[0])} – ${hm(p.clock[1])}`}
                onClick={() => {
                  close();
                  onFilter({ ...filter, clock: [p.clock[0], p.clock[1]] });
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
          filter.apps.length > 0
            ? t("search.browse.picked", {
                what: t("search.browse.apps"),
                names: filter.apps.map(appName).join(sep),
              })
            : t("search.browse.apps")
        }
        active={filter.apps.length > 0}
        clearLabel={t("search.browse.clearApps")}
        onClear={() => onFilter({ ...filter, apps: [] })}
      >
        {() =>
          apps.length === 0 ? (
            <p className={styles.note}>{t("search.browse.noRecords")}</p>
          ) : (
            apps.map((a) => (
              <MenuItem
                key={a.groupId}
                role="menuitemcheckbox"
                checked={filter.apps.includes(a.groupId)}
                lead={<AppIcon processName={a.iconProcess} fallbackColor="#8a8f98" size={14} />}
                label={displayAppName(a.displayName)}
                detail={a.minutes > 0 ? fmtMin(Math.round(a.minutes)) : undefined}
                onClick={() => onFilter({ ...filter, apps: toggle(filter.apps, a.groupId) })}
              />
            ))
          )
        }
      </FilterMenu>

      <FilterMenu
        icon={Tags}
        title={t("search.browse.categories")}
        label={
          filter.categories.length > 0
            ? t("search.browse.picked", {
                what: t("search.browse.categories"),
                names: filter.categories.map(catName).join(sep),
              })
            : t("search.browse.categories")
        }
        active={filter.categories.length > 0}
        clearLabel={t("search.browse.clearCategories")}
        onClear={() => onFilter({ ...filter, categories: [] })}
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
                  checked={filter.categories.includes(id)}
                  lead={
                    <Icon
                      className={styles.itemIcon}
                      style={{ color: c?.color }}
                      strokeWidth={2}
                      aria-hidden
                    />
                  }
                  label={catName(id)}
                  onClick={() => onFilter({ ...filter, categories: toggle(filter.categories, id) })}
                />
              );
            })
          )
        }
      </FilterMenu>

      {isFiltered(filter) && (
        <button type="button" className={styles.clearAll} onClick={() => onFilter(NO_FILTER)}>
          {t("search.browse.clearAll")}
        </button>
      )}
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
