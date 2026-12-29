import { describe, expect, it } from "vitest";
import { ocrFileLabel } from "./ocrFiles";

describe("ocrFileLabel", () => {
  it("shows the file name of a NuGet package and of the dictionary", () => {
    expect(
      ocrFileLabel(
        "https://api.nuget.org/v3-flatcontainer/microsoft.ai.directml/1.15.4/microsoft.ai.directml.1.15.4.nupkg",
      ),
    ).toBe("microsoft.ai.directml.1.15.4.nupkg");
    expect(
      ocrFileLabel(
        "https://gh-proxy.org/https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/b03f/ppocr/utils/dict/ppocrv6_dict.txt",
      ),
    ).toBe("ppocrv6_dict.txt");
  });

  it("tells the two models with the same file name apart", () => {
    const label = (repo: string) =>
      ocrFileLabel(`https://hf-mirror.com/PaddlePaddle/${repo}/resolve/28fe/inference.onnx`);
    expect(label("PP-OCRv6_small_det_onnx")).toBe("PP-OCRv6_small_det_onnx / inference.onnx");
    expect(label("PP-OCRv6_small_rec_onnx")).toBe("PP-OCRv6_small_rec_onnx / inference.onnx");
  });
});
