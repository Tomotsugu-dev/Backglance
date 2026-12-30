/**
 * 检查更新失败，是不是因为新版本里没有适合这台电脑的安装包。
 *
 * 更新插件的报错只有一句文字，没有错误码，所以只能认原文。
 */
export function isPackageMissing(message: string): boolean {
  return message.includes("were found in the response `platforms` object");
}
