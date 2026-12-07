/** How full the download bar is: what came in divided by the total, at most 1.
 *  `null` without a total: the bar then slides back and forth. */
export function progressShare(downloaded: number, total: number | null): number | null {
  if (!total || total <= 0) return null;
  return Math.min(1, downloaded / total);
}
