//! OCR 模型的说明:从哪下载、放在哪个目录、检测用什么阈值。

use std::path::PathBuf;

/// 一套 OCR 模型:三个文件的下载地址、本机目录、检测阈值。
pub(crate) struct OcrModel {
    /// `ai/ocr/` 下面的子目录名,一个版本一个目录
    pub folder: &'static str,
    pub det_url: &'static str,
    pub rec_url: &'static str,
    pub dict_url: &'static str,
    /// 字典应有的行数,要和识别模型的类数对上;下载时核对
    pub dict_lines: usize,
    /// 检测概率图的二值化阈值、框的均值阈值、扩框比,取自模型的 inference.yml
    pub det_thresh: f32,
    pub det_box_thresh: f32,
    pub det_unclip: f32,
}

pub(crate) const PP_OCRV6_SMALL: OcrModel = OcrModel {
    folder: "pp-ocrv6-small",
    det_url:
        "https://huggingface.co/PaddlePaddle/PP-OCRv6_small_det_onnx/resolve/main/inference.onnx",
    rec_url:
        "https://huggingface.co/PaddlePaddle/PP-OCRv6_small_rec_onnx/resolve/main/inference.onnx",
    dict_url: "https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/main/ppocr/utils/dict/ppocrv6_dict.txt",
    dict_lines: 18708,
    det_thresh: 0.2,
    det_box_thresh: 0.45,
    det_unclip: 1.4,
};

/// 当前用的模型。
pub(crate) const CURRENT: &OcrModel = &PP_OCRV6_SMALL;

/// 所有模型的上级目录:`<数据目录>/ai/ocr/`。v5 的三个文件直接放在这一层。
pub(crate) fn ocr_root() -> PathBuf {
    crate::storage::db_path_dir()
        .map(|p| p.join("ai").join("ocr"))
        .unwrap_or_else(|_| PathBuf::from("ai").join("ocr"))
}

impl OcrModel {
    /// 这套模型的目录:`<数据目录>/ai/ocr/<folder>/`。
    pub(crate) fn dir(&self) -> PathBuf {
        ocr_root().join(self.folder)
    }
}
