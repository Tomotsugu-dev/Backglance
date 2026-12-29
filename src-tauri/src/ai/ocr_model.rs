//! OCR 模型的说明:从哪下载、放在哪个目录、检测用什么阈值。

use std::path::PathBuf;

/// 一套 OCR 模型:三个文件的下载地址、本机目录、检测阈值。
pub(crate) struct OcrModel {
    /// `ai/ocr/` 下面的子目录名,一个版本一个目录
    pub folder: &'static str,
    /// 检测模型、识别模型、字典
    pub files: [ModelFile; 3],
    /// 字典应有的行数,要和识别模型的类数对上;下载时核对
    pub dict_lines: usize,
    /// 检测概率图的二值化阈值、框的均值阈值、扩框比,取自模型的 inference.yml
    pub det_thresh: f32,
    pub det_box_thresh: f32,
    pub det_unclip: f32,
}

/// 模型的一个文件。
pub(crate) struct ModelFile {
    /// 装进模型目录用的文件名
    pub name: &'static str,
    /// 官方下载地址,固定在一个 commit 上:指向分支的话,上游换了文件,下面两项就对不上了
    pub url: &'static str,
    pub size: u64,
    /// 导入本地文件时靠它认出是哪个文件
    pub sha256: &'static str,
}

pub(crate) const PP_OCRV6_SMALL: OcrModel = OcrModel {
    folder: "pp-ocrv6-small",
    files: [
        ModelFile {
            name: "det.onnx",
            url: "https://huggingface.co/PaddlePaddle/PP-OCRv6_small_det_onnx/resolve/28fe5895c24fd108c19eb3e8479f4ab385fbfc62/inference.onnx",
            size: 9_880_512,
            sha256: "d73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e",
        },
        ModelFile {
            name: "rec.onnx",
            url: "https://huggingface.co/PaddlePaddle/PP-OCRv6_small_rec_onnx/resolve/b8f84f0b80c529de40b4fbb3544b84fa7233a513/inference.onnx",
            size: 21_159_378,
            sha256: "5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634",
        },
        ModelFile {
            name: "dict.txt",
            url: "https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/b03f46425e8ff4442b268ce449e3eef758146cd4/ppocr/utils/dict/ppocrv6_dict.txt",
            size: 74_947,
            sha256: "b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d",
        },
    ],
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
