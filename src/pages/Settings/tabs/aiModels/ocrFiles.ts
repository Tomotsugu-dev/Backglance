/**
 * The name to show for the download address of an OCR file.
 *
 * It is the file name. Both Hugging Face models are called inference.onnx, so the name of the
 * repository goes in front of those.
 */
export function ocrFileLabel(url: string): string {
  const parts = url.split("/");
  const file = parts[parts.length - 1];
  const resolve = parts.indexOf("resolve");
  return resolve > 0 ? `${parts[resolve - 1]} / ${file}` : file;
}
