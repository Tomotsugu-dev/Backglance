/** 自己填的口令最少几个字符，和后端 `MIN_PASSPHRASE_CHARS` 一致。 */
export const MIN_PASSPHRASE_CHARS = 12;

/**
 * 口令输入框里留下的字：去掉所有空白，a–z 转大写。后端派生密钥前按同一条规则处理，
 * 用户在框里看到的就是真正用的口令。只转 a–z：别的字母转大写的结果各平台不一定一样。
 */
export function cleanPassphrase(value: string): string {
  return value.replace(/\s/g, "").replace(/[a-z]/g, (c) => c.toUpperCase());
}

/** 自己填口令时的问题：太短、两次不一样；没问题返回 null。按字符数算，和后端一致。 */
export function passphraseProblem(value: string, again: string): "tooShort" | "mismatch" | null {
  if ([...value].length < MIN_PASSPHRASE_CHARS) return "tooShort";
  if (value !== again) return "mismatch";
  return null;
}
