import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
  type SyntheticEvent,
} from "react";
import { useTranslation } from "react-i18next";
import { ChevronDown, ChevronRight, ChevronUp, Info } from "lucide-react";
import { useDurationFormatter } from "../../utils/duration";
import { ignoreKeywordFromTitle } from "../../utils/ignoreKeyword";
import { stripAppSuffix } from "../../utils/windowTitle";
import { logError } from "../../lib/logger";
import { api, type AppGroup, type TitleUsage } from "../../api/hindsight";
import { useSettings } from "../../state/settings";
import { usageChanged } from "../../state/usageVersion";
import { IconButton } from "../Button/IconButton";
import { ChartOffIcon } from "../icons/ChartOffIcon";
import { SiteIcon } from "../SiteIcon/SiteIcon";
import { useSiteIcons } from "../SiteIcon/useSiteIcons";
import { groupBySite, type SiteGroup } from "./groupBySite";
import { IgnoreButton } from "./IgnoreButton";
import { splitTitle } from "./splitTitle";
import { samePick, type WindowPick } from "./windowPick";
import drawerStyles from "./AppDetailDrawer.module.css";
import pageStyles from "./WindowTitlesPage.module.css";

/** 标题放不下时才在悬停时显示全文；上面露不出来就放到这一行下面，免得被滚动区切掉 */
function markCut(e: SyntheticEvent<HTMLElement>): void {
  const row = e.currentTarget;
  const [name, full] = row.children;
  if (!name || name.scrollWidth <= name.clientWidth) {
    delete row.dataset.cut;
    return;
  }
  const top = row.closest("[data-scroll-box]")?.getBoundingClientRect().top ?? 0;
  const fits = row.getBoundingClientRect().top - full.getBoundingClientRect().height - 4 >= top;
  row.dataset.cut = fits ? "above" : "below";
}

/** 「未识别网站」组的展开状态 key（域名里不可能出现 NUL，不会撞） */
const UNKNOWN_SITE_KEY = "\u0000unknown";

function siteKey(g: SiteGroup): string {
  return g.host ?? UNKNOWN_SITE_KEY;
}

interface WindowTitlesProps {
  app: {
    /** 显示名 —— 标题结尾的 " - {app名}" 按它剥掉 */
    name: string;
    groupId: string;
    /** 组里一个真实的 process_name；组列表拉不到时忽略规则只建在它上面 */
    iconProcess: string;
    color: string;
  };
  /** 后端按 (标题, 域名) 聚合好的用时 */
  titles: TitleUsage[];
  /** 代表进程是否浏览器 —— 是却一个域名都没有时，列表上方解释一句 */
  isBrowser: boolean;
  /** 只显示前几行，其余折叠；不传全部显示 */
  limit?: number;
  /** 每行的时长进度条；放在窄卡片里时关掉，留给标题 */
  showBars?: boolean;
  /** 外层容器的 class；列表为空时整个不渲染 */
  className?: string;
  /** `page` = 应用页的样子：通栏的行、标题里的项目名用灰字、收起的网站后面带一条看得最多的页面 */
  look?: "drawer" | "page";
  /** 点中的那一行 */
  pick?: WindowPick | null;
  /** 点了一行，或者再点一次取消（null）。不传就不能点 */
  onPick?: (pick: WindowPick | null) => void;
}

/**
 * 「具体在干啥」：按窗口标题列出用时，有网站域名时按网站分组，每行可以忽略这个窗口。
 * 应用页、应用详情抽屉和全部历史的窗口详情共用。换应用、换范围时由调用方换 key 重置。
 */
export function WindowTitles({
  app,
  titles,
  isBrowser,
  limit,
  showBars = true,
  className,
  look = "drawer",
  pick = null,
  onPick,
}: WindowTitlesProps) {
  const onPage = look === "page";
  const styles = onPage ? pageStyles : drawerStyles;
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();
  const { settings } = useSettings();

  // —— 忽略窗口（写进 settings 的 ignore 规则，行照常记录仅不计入统计）——
  // 就地反馈：成功后本地隐藏对应行 + 一条可撤销的通知；真正的过滤在后端
  // 查询里（excluded=0），下次拉取自然生效。回看/删除的全集在 分类→应用 页。
  const [ignoredKeys, setIgnoredKeys] = useState<Set<string>>(new Set());
  const [ignoreNotice, setIgnoreNotice] = useState<{
    keyword: string;
    count: number;
    targets: string[];
  } | null>(null);
  const [ignoreBusy, setIgnoreBusy] = useState(false);
  // 「按网站」里展开了的组。换了日期会重新打开，点中的那一页所在的网站要展开着
  const [openKeys, setOpenKeys] = useState<Set<string>>(
    () => new Set(pick && pick.title !== undefined ? [pick.host ?? UNKNOWN_SITE_KEY] : []),
  );
  // 传了 limit 时：顶层列表是否展开全部、哪些网站组展开了全部页面
  const [showAll, setShowAll] = useState(false);
  const [allPagesKeys, setAllPagesKeys] = useState<Set<string>>(new Set());
  // 跨 OS 合并组：规则要覆盖组内每个 process_name（mac "Code" + win
  // "Visual Studio Code"），组列表拉一次就够。
  const groupsRef = useRef<AppGroup[] | null>(null);
  const noticeTimer = useRef<number | null>(null);

  useEffect(
    () => () => {
      if (noticeTimer.current !== null) window.clearTimeout(noticeTimer.current);
    },
    [],
  );

  const resolveRuleTargets = useCallback(async (groupId: string, iconProcess: string) => {
    try {
      if (!groupsRef.current) groupsRef.current = await api.listAppGroups();
      const g = groupsRef.current.find((grp) => grp.id === groupId);
      const names = g?.members.map((m) => m.processName) ?? [];
      return names.length > 0 ? names : [iconProcess];
    } catch {
      // 组列表拉不到就退化成只对代表进程建规则——宁可少盖也别整个失败
      return [iconProcess];
    }
  }, []);

  const ignoreTitle = useCallback(
    async (rawTitle: string) => {
      if (ignoreBusy) return;
      const keyword = ignoreKeywordFromTitle(rawTitle);
      if (!keyword) return;
      setIgnoreBusy(true);
      try {
        const targets = await resolveRuleTargets(app.groupId, app.iconProcess);
        let count = 0;
        for (const p of targets) {
          count += (await api.addIgnoreRule(p, keyword)).reappliedRows;
        }
        setIgnoredKeys((prev) => new Set(prev).add(keyword));
        setIgnoreNotice({ keyword, count, targets });
        if (noticeTimer.current !== null) {
          window.clearTimeout(noticeTimer.current);
        }
        noticeTimer.current = window.setTimeout(() => setIgnoreNotice(null), 8000);
        usageChanged();
      } catch (e) {
        logError("appDetail.ignore", e);
      } finally {
        setIgnoreBusy(false);
      }
    },
    [app.groupId, app.iconProcess, ignoreBusy, resolveRuleTargets],
  );

  const undoIgnore = useCallback(async () => {
    const n = ignoreNotice;
    if (!n || ignoreBusy) return;
    setIgnoreBusy(true);
    try {
      for (const p of n.targets) {
        await api.removeIgnoreRule(p, n.keyword);
      }
      setIgnoredKeys((prev) => {
        const next = new Set(prev);
        next.delete(n.keyword);
        return next;
      });
      setIgnoreNotice(null);
      usageChanged();
    } catch (e) {
      logError("appDetail.ignoreUndo", e);
    } finally {
      setIgnoreBusy(false);
    }
  }, [ignoreNotice, ignoreBusy]);

  // 页面行原料：后端已按 (标题, 域名) 聚合，这里剥 app 名后缀、隐藏刚被忽略的行
  // （撤销即恢复；下次真实拉取由后端 excluded=0 过滤）。纯标题列表与「按网站」
  // 分组共用这一份，两种视图对"哪些行可见"永远一致。
  const pageRows = useMemo(
    () =>
      titles
        .map((tu) => ({
          title: stripAppSuffix(tu.title, app.name),
          secs: tu.secs,
          host: tu.host,
        }))
        .filter((row) => !ignoredKeys.has(ignoreKeywordFromTitle(row.title))),
    [titles, app.name, ignoredKeys],
  );

  // "具体在干啥"：跨域名合并同标题、降序（= 抹掉 host 后的单组分组）
  const byTitle = useMemo(
    () => groupBySite(pageRows.map((r) => ({ ...r, host: null })))[0]?.pages ?? [],
    [pageRows],
  );
  const titleMax = useMemo(() => Math.max(...byTitle.map((x) => x.secs), 1), [byTitle]);

  // 「按网站」：**数据里有域名才分组**——记录开关只管之后的新行，关掉它不该让
  // 已记录的域名消失。分组保留 host 维度（同标题不同网站分开计）。
  const hasHost = pageRows.some((r) => r.host !== null);
  const siteGroups = useMemo<SiteGroup[]>(
    () => (hasHost ? groupBySite(pageRows) : []),
    [hasHost, pageRows],
  );
  const siteMax = useMemo(() => Math.max(...siteGroups.map((g) => g.secs), 1), [siteGroups]);
  // 和「网站」页同一套：开了「下载网站图标」时，缺的图标也会下载回来
  const iconHosts = useMemo(
    () => (hasHost ? siteGroups.flatMap((g) => (g.host === null ? [] : [g.host])) : null),
    [hasHost, siteGroups],
  );
  const { icons } = useSiteIcons(iconHosts, settings?.downloadSiteIcons === true);
  // 组内页面已按秒数降序，每组取首项即可
  const pageMax = useMemo(
    () => Math.max(...siteGroups.map((g) => g.pages[0]?.secs ?? 0), 1),
    [siteGroups],
  );
  // 浏览器应用却一个域名都没有（升级前的记录 / 未授权 / 不支持的浏览器或系统）：
  // 在标题列表上方解释一句。用户自己关了记录开关则不提示。
  const showNoHostHint =
    isBrowser && !hasHost && pageRows.length > 0 && settings?.recordBrowserHost !== false;
  const toggleSite = (key: string) => {
    setOpenKeys((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };
  const toggleAllPages = (key: string) => {
    setAllPagesKeys((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  // 换了日期，点中的那一行可能换了位置：带着它打开时滚到看得见的地方
  const rootRef = useRef<HTMLElement>(null);
  useEffect(() => {
    void rootRef.current?.querySelector("[data-picked]")?.scrollIntoView({ block: "nearest" });
  }, []);

  /** 点中的那一行排在第几。它在折叠起来的部分里时要展开；取消选中以后也别收回去，焦点还在那一行上 */
  const isFolded = (at: number) => limit !== undefined && at >= limit;
  const pickedAt =
    pick === null
      ? -1
      : hasHost
        ? siteGroups.findIndex((g) => g.host === pick.host)
        : byTitle.findIndex((r) => r.title === pick.title);
  const pickFolded = isFolded(pickedAt);
  useEffect(() => {
    if (pickFolded) setShowAll(true);
  }, [pickFolded]);
  const allShown = showAll || pickFolded;
  const toggleAll = () => {
    setShowAll(!allShown);
    // 收起时它跟着藏起来，图上就不能还画着它
    if (allShown && pickFolded) onPick?.(null);
  };

  // 忽略掉最后一行后列表会空，但通知条（含撤销）必须还在
  if (byTitle.length === 0 && !ignoreNotice) return null;

  const togglePick = (p: WindowPick) => onPick?.(samePick(pick, p) ? null : p);

  const fmtSecs = (secs: number): string => fmtHM(Math.max(1, Math.round(secs / 60)));
  // 应用页的条和上面的时间图是同一个颜色
  const barColor = onPage ? app.color : `color-mix(in oklab, ${app.color} 70%, transparent)`;
  const titleText = (title: string): ReactNode => {
    if (!onPage) return title || t("appDetail.untitled");
    // 没读到标题的几个窗口合在这一行里，不是某一个叫「无标题」的窗口
    if (title === "") return t("appDetail.untitledWindows");
    const [head, tail] = splitTitle(title);
    return (
      <>
        {head}
        {tail && <span className={styles.titleTail}>{tail}</span>}
      </>
    );
  };
  const cut = <T,>(rows: T[], all: boolean) =>
    limit === undefined || all ? rows : rows.slice(0, limit);
  const bar = (secs: number, max: number) =>
    showBars && (
      <span className={styles.titleBarWrap}>
        <span
          className={styles.titleBar}
          style={{ width: `${(secs / max) * 100}%`, background: barColor }}
        />
      </span>
    );

  // 超过 limit 时的「展开剩余 N 项 / 收起」
  const moreToggle = (total: number, expanded: boolean, onToggle: () => void) =>
    limit !== undefined &&
    total > limit && (
      <button type="button" className={styles.moreBtn} onClick={onToggle}>
        {expanded ? (
          <>
            <ChevronUp size={14} strokeWidth={2} aria-hidden />
            {t("components.rankedList.collapse")}
          </>
        ) : (
          <>
            <ChevronDown size={14} strokeWidth={2} aria-hidden />
            {t("components.rankedList.expand", { count: total - limit })}
          </>
        )}
      </button>
    );

  /** 应用页里一行的主体：能点时是按钮，点了看它什么时候用的 */
  const rowMain = (self: WindowPick, children: ReactNode) =>
    onPick ? (
      <button
        type="button"
        className={styles.rowMain}
        aria-pressed={samePick(pick, self)}
        onClick={() => togglePick(self)}
        onMouseEnter={markCut}
        onFocus={markCut}
      >
        {children}
      </button>
    ) : (
      // eslint-disable-next-line jsx-a11y/no-static-element-interactions
      <div className={styles.rowMain} onMouseEnter={markCut}>
        {children}
      </div>
    );

  // 页面行：纯标题列表与「按网站」分组共用同一套行（含忽略按钮）。
  // key 用标题（同一组里已经合并过，不会重复）：用时每 30 秒会变，按名次的话按钮会换成别的窗口的
  const renderPageRow = (row: { title: string; secs: number }, max: number, self: WindowPick) => {
    const time = <span className={styles.titleTime}>{fmtSecs(row.secs)}</span>;
    if (onPage) {
      return (
        <li
          key={row.title}
          className={styles.titleRow}
          data-picked={samePick(pick, self) || undefined}
        >
          {rowMain(
            self,
            <>
              <span className={styles.titleName}>{titleText(row.title)}</span>
              <span className={styles.fullTitle} aria-hidden>
                {row.title}
              </span>
              {bar(row.secs, max)}
              {time}
            </>,
          )}
          {row.title !== "" && (
            <IgnoreButton
              title={row.title}
              titles={titles}
              appName={app.name}
              disabled={ignoreBusy}
              onIgnore={() => void ignoreTitle(row.title)}
            />
          )}
        </li>
      );
    }
    return (
      <li key={row.title} className={styles.titleRow}>
        <span className={styles.titleName} title={row.title || t("appDetail.untitled")}>
          {titleText(row.title)}
        </span>
        {bar(row.secs, max)}
        {time}
        {row.title !== "" && (
          <IconButton
            size="sm"
            icon={ChartOffIcon}
            label={t("appDetail.ignore.button")}
            className={styles.ignoreBtn}
            disabled={ignoreBusy}
            onClick={() => void ignoreTitle(row.title)}
          />
        )}
      </li>
    );
  };

  const renderSite = (g: SiteGroup) => {
    const key = siteKey(g);
    const self: WindowPick = { host: g.host };
    const pickedPage = g.pages.findIndex((p) => samePick(pick, { host: g.host, title: p.title }));
    const isOpen = openKeys.has(key);
    const allPages = allPagesKeys.has(key) || isFolded(pickedPage);
    const label = g.host ?? t("appDetail.sites.unknown");
    const toggle = () => {
      toggleSite(key);
      // 收起以后看不见那一页了，图上换成整个网站
      if (isOpen && pickedPage >= 0) onPick?.(self);
    };
    const chevron = (
      <ChevronRight
        size={14}
        strokeWidth={2}
        className={`${styles.siteChevron} ${isOpen ? styles.siteChevronOpen : ""}`}
        aria-hidden
      />
    );
    const main = (
      <>
        <SiteIcon path={g.host === null ? undefined : icons[g.host]} />
        <span className={`${styles.siteHost} ${g.host === null ? styles.siteHostUnknown : ""}`}>
          {label}
        </span>
        {g.host === null && (
          <Info size={13} strokeWidth={2} className={styles.siteInfo} aria-hidden />
        )}
        {onPage && !isOpen && (
          // 露出来的只是其中一个标题，行尾是整个网站的用时，所以写明一共几个
          <span className={styles.sitePeek}>
            <span>{g.pages[0]?.title}</span>
            {g.pages.length > 1 && (
              <span>
                {t("appDetail.moreTitles", { total: g.pages.length, more: g.pages.length - 1 })}
              </span>
            )}
          </span>
        )}
        {bar(g.secs, siteMax)}
        <span className={styles.titleTime}>{fmtSecs(g.secs)}</span>
      </>
    );
    return (
      <li key={key} className={styles.siteGroup}>
        {onPick ? (
          // 箭头只管展开；点别处看这个网站什么时候用的，顺便展开
          <div className={styles.siteRow} data-picked={samePick(pick, self) || undefined}>
            <button
              type="button"
              className={styles.siteToggle}
              aria-expanded={isOpen}
              aria-label={label}
              onClick={toggle}
            >
              {chevron}
            </button>
            <button
              type="button"
              className={styles.rowMain}
              title={g.host === null ? t("appDetail.sites.unknownHint") : label}
              aria-pressed={samePick(pick, self)}
              onClick={() => {
                if (!isOpen) toggleSite(key);
                togglePick(self);
              }}
            >
              {main}
            </button>
          </div>
        ) : (
          <button
            type="button"
            className={styles.siteHead}
            onClick={toggle}
            aria-expanded={isOpen}
            title={g.host === null ? t("appDetail.sites.unknownHint") : label}
          >
            {chevron}
            {main}
          </button>
        )}
        {isOpen && (
          <>
            <ul className={styles.pageList}>
              {cut(g.pages, allPages).map((p) =>
                renderPageRow(p, pageMax, { host: g.host, title: p.title }),
              )}
            </ul>
            {moreToggle(g.pages.length, allPages, () => {
              if (allPagesKeys.has(key) === allPages) toggleAllPages(key);
              if (allPages && isFolded(pickedPage)) onPick?.(self);
            })}
          </>
        )}
      </li>
    );
  };

  return (
    <section
      ref={rootRef}
      className={className}
      style={onPage ? ({ "--row": app.color } as CSSProperties) : undefined}
    >
      {ignoreNotice && (
        <div className={styles.ignoreNotice} role="status">
          <span className={styles.ignoreNoticeText}>
            {t("appDetail.ignore.done", { count: ignoreNotice.count })}
          </span>
          <button
            type="button"
            className={styles.ignoreUndoBtn}
            onClick={() => void undoIgnore()}
            disabled={ignoreBusy}
          >
            {t("appDetail.ignore.undo")}
          </button>
        </div>
      )}
      {onPage && (
        <header className={styles.head}>
          <h2>{t(hasHost ? "appDetail.websites" : "appDetail.windows")}</h2>
          {onPick && pick === null && <span>{t("appDetail.pickHint")}</span>}
        </header>
      )}
      {hasHost ? (
        <>
          {!onPage && <h3 className={styles.sectionTitle}>{t("appDetail.sites.title")}</h3>}
          <ul className={styles.siteList}>{cut(siteGroups, allShown).map(renderSite)}</ul>
          {moreToggle(siteGroups.length, allShown, toggleAll)}
        </>
      ) : (
        <>
          {showNoHostHint && (
            <p className={styles.siteHint}>
              <Info size={14} strokeWidth={2} aria-hidden />
              <span>{t("appDetail.sites.noHost")}</span>
            </p>
          )}
          <ul className={styles.titleList}>
            {cut(byTitle, allShown).map((row) =>
              renderPageRow(row, titleMax, { host: null, title: row.title }),
            )}
          </ul>
          {moreToggle(byTitle.length, allShown, toggleAll)}
        </>
      )}
    </section>
  );
}
