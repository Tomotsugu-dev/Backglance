import { History, Sparkles, Cloud, MessageSquare, Settings, LayoutGrid } from "lucide-react";
import { CalendarTodayIcon } from "../components/icons/CalendarTodayIcon";
import { CalendarWeekIcon } from "../components/icons/CalendarWeekIcon";
import { CalendarMonthIcon } from "../components/icons/CalendarMonthIcon";
import type { NavItem } from "../types/nav";

export const ROUTES = {
  today: "/",
  week: "/week",
  month: "/month",
  history: "/history",
  chat: "/chat",
  aiSummary: "/ai",
  /** The old AI settings page; it is now Settings → AI. Kept only for redirects */
  aiSettings: "/ai/settings",
  devices: "/devices",
  categories: "/categories",
  /** 旧的独立「应用」页;现已并入 /categories 的 tab,这里只留给重定向用 */
  apps: "/apps",
  settings: "/settings",
  /** A plugin page in the main window: /plugins/<plugin id> */
  plugin: "/plugins",
  /** The plugin market and installed plugins */
  settingsPlugins: "/settings/plugins",
  /** Settings → AI → Models: the models of the reports, local models, cloud API connections and
   *  the local engine */
  settingsAi: "/settings/ai",
  /** Settings → AI → Summaries: the categories the AI sees, the schedules and the time segments */
  settingsAiSummary: "/settings/ai/summary",
  /** Settings → AI → Prompt */
  settingsAiPrompt: "/settings/ai/prompt",
} as const;

/**
 * Old addresses of the AI settings, and where each one is now.
 *
 * The AI settings page and the AI models tab of Settings became Settings → AI.
 */
export const AI_SETTINGS_REDIRECTS: Readonly<Record<string, string>> = {
  [ROUTES.aiSettings]: ROUTES.settingsAi,
  [`${ROUTES.aiSettings}/models`]: ROUTES.settingsAi,
  [`${ROUTES.aiSettings}/external`]: ROUTES.settingsAi,
  [`${ROUTES.aiSettings}/general`]: ROUTES.settingsAiSummary,
  [`${ROUTES.aiSettings}/prompt`]: ROUTES.settingsAiPrompt,
  [`${ROUTES.settings}/models`]: ROUTES.settingsAi,
  [`${ROUTES.settings}/engine`]: ROUTES.settingsAi,
};

// 注：label 已改为 labelKey（i18n 翻译键），渲染时由组件通过 t() 解析
export const NAV_ITEMS: NavItem[] = [
  {
    path: ROUTES.today,
    labelKey: "nav.items.today",
    icon: CalendarTodayIcon,
    group: "primary",
    color: "#f97316",
    end: true,
  },
  {
    path: ROUTES.week,
    labelKey: "nav.items.week",
    icon: CalendarWeekIcon,
    group: "primary",
    color: "#3b82f6",
  },
  {
    path: ROUTES.month,
    labelKey: "nav.items.month",
    icon: CalendarMonthIcon,
    group: "primary",
    color: "#8b5cf6",
  },
  {
    path: ROUTES.history,
    labelKey: "nav.items.history",
    icon: History,
    group: "primary",
    color: "#14b8a6",
  },
  {
    path: ROUTES.chat,
    labelKey: "nav.items.chat",
    icon: MessageSquare,
    group: "ai",
    color: "#ec4899",
  },
  {
    path: ROUTES.aiSummary,
    labelKey: "nav.items.aiSummary",
    icon: Sparkles,
    group: "ai",
    color: "#d946ef",
  },
  {
    path: ROUTES.categories,
    labelKey: "nav.items.categories",
    icon: LayoutGrid,
    group: "data",
    color: "#0ea5e9",
  },
  {
    path: ROUTES.devices,
    labelKey: "nav.items.devices",
    icon: Cloud,
    group: "data",
    color: "#10b981",
  },
  {
    path: ROUTES.settings,
    labelKey: "nav.items.settings",
    icon: Settings,
    group: "system",
    color: "#64748b",
  },
];

/**
 * Returns the sidebar item that is highlighted on this path, or undefined when none is.
 *
 * Uses the sidebar links' rule: an `end` item matches only its own path, and the others also
 * match every path under them.
 */
export function navItemForPath(pathname: string): NavItem | undefined {
  return NAV_ITEMS.find((item) =>
    item.end
      ? pathname === item.path
      : pathname === item.path || pathname.startsWith(`${item.path}/`),
  );
}
