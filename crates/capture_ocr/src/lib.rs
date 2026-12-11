//! 屏幕捕获、贴图元数据与可插拔 OCR 引擎模块
//!
//! 默认使用 Windows 内置 WinRT `Media::Ocr`（零额外安装包体积），同时预留离线模型扩展位。

use anyhow::Result;
use image::RgbaImage;
use serde::{Deserialize, Serialize};

/// 屏幕/图像像素矩形区域
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// OCR 识别出的单行文本及其在图像中的定位框（用于贴图上原位划选）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrLine {
    pub text: String,
    pub bounds: PixelRect,
}

/// 统一 OCR 引擎抽象，便于在 WinRT OCR 与本地 ONNX/PaddleOCR 之间热切换
pub trait OcrEngine: Send + Sync {
    /// 引擎名称标识（如 `"winrt-ocr"`）
    fn name(&self) -> &'static str;

    /// 对 RGBA 选区图像执行文字识别
    fn recognize(&self, image: &RgbaImage) -> Result<Vec<OcrLine>>;
}
