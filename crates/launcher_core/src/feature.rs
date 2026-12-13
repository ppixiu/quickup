//! 垂直功能模块装配契约（`FeatureModule` / `FeatureRegistrar`）
//!
//! 任何新功能（如剪贴板、截图贴图、计算器、书签）均可实现 `FeatureModule`，
//! 一次性向微内核注册检索源、右键动作提供者与预览解析器，做到零核心代码侵入。

use crate::SearchProvider;
use crate::actions::ContextActionProvider;
use crate::preview::PreviewProvider;
use std::sync::Arc;

/// 供 `FeatureModule::register` 调用的微内核注册器
#[derive(Default)]
pub struct FeatureRegistrar {
    pub(crate) search_providers: Vec<Arc<dyn SearchProvider>>,
    pub(crate) context_providers: Vec<Arc<dyn ContextActionProvider>>,
    pub(crate) preview_providers: Vec<Arc<dyn PreviewProvider>>,
}

impl FeatureRegistrar {
    pub fn add_search_provider(&mut self, provider: Arc<dyn SearchProvider>) {
        self.search_providers.push(provider);
    }

    pub fn add_context_action_provider(&mut self, provider: Arc<dyn ContextActionProvider>) {
        self.context_providers.push(provider);
    }

    pub fn add_preview_provider(&mut self, provider: Arc<dyn PreviewProvider>) {
        self.preview_providers.push(provider);
    }
}

/// 垂直功能模块统一装配接口
pub trait FeatureModule: Send + Sync {
    /// 模块唯一标识（如 `"apps"`、`"files"`、`"clipboard"`、`"capture_ocr"`）
    fn id(&self) -> &'static str;

    /// 向微内核注册该模块提供的所有扩展能力
    fn register(&self, registrar: &mut FeatureRegistrar);
}
