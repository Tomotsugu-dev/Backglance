const SEPARATORS = [" — ", " – ", " - ", " · ", " | "];

/**
 * 把窗口标题从最后一个分隔符切成两半：前面是正在看的东西，后面通常是项目名或网站名。
 *
 * 后一半带着分隔符，两半接起来就是原标题。没有分隔符，或者分隔符在开头，后一半是空的。
 */
export function splitTitle(title: string): [head: string, tail: string] {
  const at = Math.max(...SEPARATORS.map((s) => title.lastIndexOf(s)));
  return at > 0 ? [title.slice(0, at), title.slice(at)] : [title, ""];
}
