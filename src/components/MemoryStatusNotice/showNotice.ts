import { setMemoryNoticeCollapsed } from "../../state/memoryStatus";

/** Brings the off notice back from the sidebar, and scrolls the content up to it. */
export function showMemoryNotice() {
  setMemoryNoticeCollapsed(false);
  document.querySelector("main")?.scrollTo({ top: 0, behavior: "smooth" });
}
