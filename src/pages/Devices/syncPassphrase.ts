/** 自己填的口令最少几个字符，和后端 `MIN_PASSPHRASE_CHARS` 一致。 */
export const MIN_PASSPHRASE_CHARS = 12;

/** 自己填口令时的问题：太短、两次不一样；没问题返回 null。按字符数算，和后端一致。 */
export function passphraseProblem(value: string, again: string): "tooShort" | "mismatch" | null {
  if ([...value].length < MIN_PASSPHRASE_CHARS) return "tooShort";
  if (value !== again) return "mismatch";
  return null;
}
