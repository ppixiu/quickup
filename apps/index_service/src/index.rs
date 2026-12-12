//! 紧凑内存文件索引引擎（Everything 级低内存设计）
//!
//! 绝不在内存中保存完整路径：仅存 `HashMap<FRN, FileNode>` + 连续 UTF-8 文件名池 `name_arena`，
//! 命中 Top-N 或分页窗口后再沿 `parent_frn` 回溯拼出完整路径。

use launcher_protocol::{FileHit, IndexStats, SearchRequest, SearchResponse, SearchScope};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::Mutex;

const FLAG_DIR: u8 = 0b0000_0001;
const MAX_CACHED_HITS: usize = 4_000;

/// 单个文件/目录的极简内存节点（仅 16 字节有效字段，消除小 `String` 堆分配）
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FileNode {
    pub parent_frn: u64,
    pub name_off: u32,
    pub name_len: u16,
    pub flags: u8,
}

impl FileNode {
    pub fn is_dir(self) -> bool {
        (self.flags & FLAG_DIR) != 0
    }
}

/// 连续扁平扫描条目（紧致数组顺序扫描，彻底消除 HashMap 散列跳转造成的 CPU Cache Miss）
#[derive(Debug, Clone, Copy)]
pub struct FlatEntry {
    pub frn: u64,
    pub lower_off: u32,
    pub lower_len: u16,
    pub flags: u8,
}

impl FlatEntry {
    #[inline]
    pub fn is_dir(self) -> bool {
        (self.flags & FLAG_DIR) != 0
    }
}

/// 单个磁盘卷的紧凑内存索引
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeIndex {
    /// 卷根前缀（例如 `"C:"` 或降级模式下的基础目录）
    pub root_prefix: String,
    /// 根目录 FRN（NTFS 通常为 `5`，降级扫描约定为 `0`）
    pub root_frn: u64,
    pub journal_id: u64,
    pub next_usn: i64,
    pub nodes: HashMap<u64, FileNode>,
    pub name_arena: Vec<u8>,
    /// 供检索热路径顺序扫描的扁平数组（不落盘，加载/建库后毫秒级构建）
    #[serde(skip)]
    pub flat_entries: Vec<FlatEntry>,
    /// 预计算好的全小写 UTF-8 连续文件名池（查询时零分配、零大小写转换）
    #[serde(skip)]
    pub lower_arena: Vec<u8>,
}

impl VolumeIndex {
    pub fn new(root_prefix: impl Into<String>, root_frn: u64) -> Self {
        Self {
            root_prefix: root_prefix.into(),
            root_frn,
            journal_id: 0,
            next_usn: 0,
            nodes: HashMap::new(),
            name_arena: Vec::with_capacity(1024 * 64),
            flat_entries: Vec::new(),
            lower_arena: Vec::new(),
        }
    }

    /// 将 `nodes` 压缩为 CPU 缓存友好的连续扁平数组 + 预小写缓冲，使 60 万条全盘检索进入毫秒级
    pub fn rebuild_flat_cache(&mut self) {
        self.flat_entries.clear();
        self.flat_entries.reserve(self.nodes.len());
        self.lower_arena.clear();
        self.lower_arena.reserve(self.name_arena.len());

        for (&frn, &node) in &self.nodes {
            let start = node.name_off as usize;
            let end = start + node.name_len as usize;
            let Some(raw) = self.name_arena.get(start..end) else {
                continue;
            };
            let Ok(name) = std::str::from_utf8(raw) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let lower_off = match u32::try_from(self.lower_arena.len()) {
                Ok(v) => v,
                Err(_) => break,
            };
            if name.is_ascii() {
                for &b in raw {
                    self.lower_arena.push(b.to_ascii_lowercase());
                }
            } else {
                let lowered = name.to_lowercase();
                self.lower_arena.extend_from_slice(lowered.as_bytes());
            }
            let lower_len = (self.lower_arena.len() - lower_off as usize).min(u16::MAX as usize) as u16;
            self.flat_entries.push(FlatEntry {
                frn,
                lower_off,
                lower_len,
                flags: node.flags,
            });
        }
    }

    #[inline]
    pub fn lower_name_of(&self, entry: FlatEntry) -> &[u8] {
        let start = entry.lower_off as usize;
        let end = start + entry.lower_len as usize;
        self.lower_arena.get(start..end).unwrap_or(&[])
    }

    /// 新增或更新（含重命名/移动）节点，将 UTF-8 文件名顺序追加至内存池
    pub fn upsert_entry(&mut self, frn: u64, parent_frn: u64, name: &str, is_dir: bool) {
        if name.is_empty() || name.len() > u16::MAX as usize {
            return;
        }
        let off = match u32::try_from(self.name_arena.len()) {
            Ok(v) => v,
            Err(_) => return,
        };
        self.name_arena.extend_from_slice(name.as_bytes());
        let flags = if is_dir { FLAG_DIR } else { 0 };
        self.nodes.insert(
            frn,
            FileNode {
                parent_frn,
                name_off: off,
                name_len: name.len() as u16,
                flags,
            },
        );
    }

    /// 删除指定 FRN 节点
    pub fn remove_entry(&mut self, frn: u64) {
        self.nodes.remove(&frn);
    }

    /// 从连续内存池中零拷贝读取节点文件名
    pub fn name_of(&self, node: FileNode) -> &str {
        let start = node.name_off as usize;
        let end = start + node.name_len as usize;
        self.name_arena
            .get(start..end)
            .and_then(|s| std::str::from_utf8(s).ok())
            .unwrap_or("")
    }

    /// 沿 `parent_frn` 链回溯拼接完整绝对路径（含深度防环保护）
    pub fn resolve_full_path(&self, frn: u64) -> Option<String> {
        let mut segments: Vec<&str> = Vec::with_capacity(8);
        let mut cursor = frn;
        for _ in 0..64 {
            let node = self.nodes.get(&cursor)?;
            let name = self.name_of(*node);
            if !name.is_empty() {
                segments.push(name);
            }
            if node.parent_frn == self.root_frn || node.parent_frn == cursor {
                break;
            }
            if !self.nodes.contains_key(&node.parent_frn) {
                break;
            }
            cursor = node.parent_frn;
        }
        if segments.is_empty() {
            return None;
        }
        segments.reverse();
        let mut full = String::with_capacity(self.root_prefix.len() + segments.len() * 16);
        let prefix = self.root_prefix.trim_end_matches('\\');
        if !prefix.is_empty() {
            full.push_str(prefix);
        }
        for (i, seg) in segments.into_iter().enumerate() {
            if !full.is_empty() || i > 0 {
                full.push('\\');
            }
            full.push_str(seg);
        }
        Some(full)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct QueryCacheKey {
    query: String,
    extensions: Vec<String>,
    dirs_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HitRef {
    score: i64,
    vol_idx: usize,
    frn: u64,
}

impl Ord for HitRef {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.score
            .cmp(&other.score)
            .then_with(|| other.vol_idx.cmp(&self.vol_idx))
            .then_with(|| other.frn.cmp(&self.frn))
    }
}

impl PartialOrd for HitRef {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

struct LastQueryCache {
    key: QueryCacheKey,
    total_hits: u64,
    hits: Vec<HitRef>,
}

/// 跨多卷统一内存索引管理器（含排除规则与独立锁保护的分页缓存，支持只读并发与多核并行检索）
#[derive(Default)]
pub struct MultiVolumeIndex {
    volumes: Vec<VolumeIndex>,
    ready: bool,
    used_ntfs: bool,
    exclude_paths: Vec<String>,
    exclude_exts: Vec<String>,
    last_cache: Mutex<Option<LastQueryCache>>,
}

impl MultiVolumeIndex {
    pub fn set_volumes(&mut self, mut volumes: Vec<VolumeIndex>, used_ntfs: bool) {
        for vol in &mut volumes {
            vol.rebuild_flat_cache();
        }
        self.volumes = volumes;
        self.ready = true;
        self.used_ntfs = used_ntfs;
        *self.last_cache.lock().unwrap() = None;
    }

    /// 每完成单个磁盘扫描立即并入内存索引，并构建扁平预小写缓存，避免大盘未扫完前不可用
    pub fn upsert_volume(&mut self, mut vol: VolumeIndex, used_ntfs: bool) {
        vol.rebuild_flat_cache();
        if let Some(slot) = self
            .volumes
            .iter_mut()
            .find(|v| !v.root_prefix.is_empty() && v.root_prefix.eq_ignore_ascii_case(&vol.root_prefix))
        {
            *slot = vol;
        } else {
            self.volumes.push(vol);
        }
        self.ready = true;
        self.used_ntfs = used_ntfs;
        *self.last_cache.lock().unwrap() = None;
    }

    pub fn snapshot_volumes(&self) -> Vec<VolumeIndex> {
        self.volumes.clone()
    }

    pub fn volume_mut(&mut self, idx: usize) -> Option<&mut VolumeIndex> {
        *self.last_cache.lock().unwrap() = None;
        self.volumes.get_mut(idx)
    }

    pub fn update_excludes(&mut self, paths: Vec<String>, extensions: Vec<String>) {
        self.exclude_paths = paths.into_iter().map(|s| s.to_ascii_lowercase()).collect();
        self.exclude_exts = extensions
            .into_iter()
            .map(|s| s.trim_start_matches('.').to_ascii_lowercase())
            .collect();
        *self.last_cache.lock().unwrap() = None;
    }

    pub fn stats(&self) -> IndexStats {
        let total_entries: u64 = self.volumes.iter().map(|v| v.nodes.len() as u64).sum();
        IndexStats {
            indexed_volumes: self.volumes.len(),
            total_entries,
            ready: self.ready,
            used_ntfs: self.used_ntfs,
        }
    }

    /// 多核并行两阶段检索：只读借用所有卷并行扫描 + 零分配前缀/子串加权 + 最小堆全局 Top-K 归并
    pub fn search(&self, req: &SearchRequest) -> SearchResponse {
        let parsed = parse_inline_query(&req.query, &req.scope);
        let cache_key = QueryCacheKey {
            query: parsed.text.clone(),
            extensions: parsed.extensions.clone(),
            dirs_only: parsed.dirs_only,
        };

        // 若与最近一次查询完全一致，直接从分页缓存切片返回，大窗口翻页零重算
        {
            let guard = self.last_cache.lock().unwrap();
            if let Some(cache) = guard.as_ref() {
                if cache.key == cache_key {
                    return self.materialize_page(req.req_id, cache, req.offset, req.limit);
                }
            }
        }

        let query_lower = parsed.text.to_lowercase();
        let query_bytes = query_lower.as_bytes();
        let ascii_probe: Vec<u8> = query_bytes
            .iter()
            .copied()
            .filter(|b| b.is_ascii_alphanumeric())
            .collect();

        // 按卷多核顺序扫描扁平数组（零 HashMap 跳转、零大小写转换、子串直出免跑模糊 DP）
        let per_vol_results: Vec<(u64, Vec<HitRef>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = self
                .volumes
                .iter()
                .enumerate()
                .map(|(vol_idx, vol)| {
                    let parsed_ref = &parsed;
                    let probe_ref = &ascii_probe;
                    let exclude_exts = &self.exclude_exts;
                    scope.spawn(move || {
                        let mut matcher = Matcher::new(Config::DEFAULT);
                        let pattern = (!parsed_ref.text.is_empty()).then(|| {
                            Pattern::parse(
                                &parsed_ref.text,
                                CaseMatching::Ignore,
                                Normalization::Smart,
                            )
                        });
                        let mut buf = Vec::new();
                        let mut local_heap: BinaryHeap<Reverse<HitRef>> =
                            BinaryHeap::with_capacity(MAX_CACHED_HITS.min(2048) + 1);
                        let mut local_total: u64 = 0;
                        let mut strong_hits: usize = 0;

                        for &entry in &vol.flat_entries {
                            if parsed_ref.dirs_only && !entry.is_dir() {
                                continue;
                            }
                            let lower_bytes = vol.lower_name_of(entry);
                            if lower_bytes.is_empty()
                                || (!exclude_exts.is_empty()
                                    && matches_any_ext_bytes(lower_bytes, exclude_exts))
                            {
                                continue;
                            }
                            if !parsed_ref.extensions.is_empty()
                                && !matches_any_ext_bytes(lower_bytes, &parsed_ref.extensions)
                            {
                                continue;
                            }

                            let score = if query_bytes.is_empty() {
                                if entry.is_dir() { 20 } else { 10 }
                            } else if let Some(sub_score) =
                                score_lower_substring(lower_bytes, query_bytes)
                            {
                                // 极速通道：预小写字节子串直接命中，跳过 UTF-32 与模糊 DP
                                strong_hits += 1;
                                sub_score + if entry.is_dir() { 25 } else { 0 }
                            } else if strong_hits < 128
                                && !probe_ref.is_empty()
                                && fast_lower_subseq(lower_bytes, probe_ref)
                            {
                                // 模糊补全通道：仅当子串命中较少时对子序列候选调用 nucleo-matcher
                                let Some(pat) = &pattern else {
                                    continue;
                                };
                                let Ok(name_str) = std::str::from_utf8(lower_bytes) else {
                                    continue;
                                };
                                let hay = Utf32Str::new(name_str, &mut buf);
                                let Some(s) = pat.score(hay, &mut matcher) else {
                                    continue;
                                };
                                s as i64 + if entry.is_dir() { 20 } else { 0 }
                            } else {
                                continue;
                            };

                            local_total += 1;
                            let candidate = HitRef {
                                score,
                                vol_idx,
                                frn: entry.frn,
                            };
                            if local_heap.len() < MAX_CACHED_HITS {
                                local_heap.push(Reverse(candidate));
                            } else if let Some(min_top) = local_heap.peek() {
                                if candidate.score > min_top.0.score {
                                    local_heap.pop();
                                    local_heap.push(Reverse(candidate));
                                }
                            }
                        }

                        (
                            local_total,
                            local_heap.into_iter().map(|Reverse(h)| h).collect(),
                        )
                    })
                })
                .collect();

            handles
                .into_iter()
                .filter_map(|h| h.join().ok())
                .collect()
        });

        // 归并各卷 Top-K 命中
        let mut total_hits: u64 = 0;
        let mut merged: BinaryHeap<Reverse<HitRef>> =
            BinaryHeap::with_capacity(MAX_CACHED_HITS + 1);
        for (vol_total, vol_hits) in per_vol_results {
            total_hits += vol_total;
            for candidate in vol_hits {
                if merged.len() < MAX_CACHED_HITS {
                    merged.push(Reverse(candidate));
                } else if let Some(min_top) = merged.peek() {
                    if candidate.score > min_top.0.score {
                        merged.pop();
                        merged.push(Reverse(candidate));
                    }
                }
            }
        }

        let mut hits: Vec<HitRef> = merged.into_iter().map(|Reverse(h)| h).collect();
        hits.sort_by(|a, b| b.cmp(a));
        let cache = LastQueryCache {
            key: cache_key,
            total_hits,
            hits,
        };
        let resp = self.materialize_page(req.req_id, &cache, req.offset, req.limit);
        *self.last_cache.lock().unwrap() = Some(cache);
        resp
    }
}

impl MultiVolumeIndex {
    fn materialize_page(
        &self,
        req_id: u64,
        cache: &LastQueryCache,
        offset: usize,
        limit: usize,
    ) -> SearchResponse {
        let mut items = Vec::with_capacity(limit.min(cache.hits.len().saturating_sub(offset)));
        for hit in cache.hits.iter().skip(offset).take(limit) {
            if let Some(vol) = self.volumes.get(hit.vol_idx) {
                if let Some(&node) = vol.nodes.get(&hit.frn) {
                    if let Some(full_path) = vol.resolve_full_path(hit.frn) {
                        if self.is_excluded_path(&full_path) {
                            continue;
                        }
                        items.push(FileHit {
                            name: vol.name_of(node).to_string(),
                            full_path,
                            is_dir: node.is_dir(),
                            score: hit.score,
                        });
                    }
                }
            }
        }
        let has_more = offset.saturating_add(limit) < cache.hits.len();
        SearchResponse {
            req_id,
            total_hits: cache.total_hits,
            items,
            has_more,
        }
    }

    fn is_excluded_path(&self, full_path: &str) -> bool {
        if self.exclude_paths.is_empty() {
            return false;
        }
        let lower = full_path.to_ascii_lowercase();
        self.exclude_paths.iter().any(|p| lower.contains(p))
    }
}

struct ParsedQuery {
    text: String,
    extensions: Vec<String>,
    dirs_only: bool,
}

/// 解析行内过滤语法：`ext:rs`、`ext:pdf,md`、`dir:`
fn parse_inline_query(raw: &str, scope: &SearchScope) -> ParsedQuery {
    let mut extensions: Vec<String> = scope
        .extensions
        .iter()
        .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    let mut dirs_only = scope.dirs_only;
    let mut text_parts = Vec::new();

    for token in raw.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("ext:") {
            for ext in rest.split(',') {
                let clean = ext.trim().trim_start_matches('.');
                if !clean.is_empty() {
                    extensions.push(clean.to_string());
                }
            }
        } else if lower == "dir:" || lower == "folder:" {
            dirs_only = true;
        } else {
            text_parts.push(token);
        }
    }
    extensions.sort();
    extensions.dedup();
    ParsedQuery {
        text: text_parts.join(" "),
        extensions,
        dirs_only,
    }
}

#[inline]
fn matches_any_ext_bytes(lower_name: &[u8], lower_exts: &[String]) -> bool {
    let Some(dot_pos) = lower_name.iter().rposition(|&b| b == b'.') else {
        return false;
    };
    let ext = &lower_name[dot_pos + 1..];
    lower_exts.iter().any(|e| e.as_bytes() == ext)
}

/// 零分配预小写字节子串打分（精确匹配 > 前缀匹配 > 子串匹配，短文件名优先）
#[inline]
fn score_lower_substring(hay: &[u8], needle: &[u8]) -> Option<i64> {
    if hay.len() < needle.len() {
        return None;
    }
    let len_penalty = (hay.len() - needle.len()).min(200) as i64;
    if hay.len() == needle.len() && hay == needle {
        return Some(1200);
    }
    if hay.starts_with(needle) {
        return Some(900 - len_penalty);
    }
    let first = needle[0];
    let last_start = hay.len() - needle.len();
    let mut i = 0;
    while i <= last_start {
        if hay[i] == first && &hay[i..i + needle.len()] == needle {
            return Some(600 - len_penalty - (i.min(100) as i64));
        }
        i += 1;
    }
    None
}

#[inline]
fn fast_lower_subseq(hay_lower: &[u8], needle_lower: &[u8]) -> bool {
    let mut ni = 0;
    for &b in hay_lower {
        if b == needle_lower[ni] {
            ni += 1;
            if ni == needle_lower.len() {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_resolves_path_and_paginates_from_cache() {
        let mut vol = VolumeIndex::new("D:", 5);
        vol.upsert_entry(10, 5, "Dev", true);
        vol.upsert_entry(11, 10, "quickup", true);
        vol.upsert_entry(12, 11, "main.rs", false);
        vol.upsert_entry(13, 11, "readme.md", false);

        assert_eq!(vol.resolve_full_path(12).as_deref(), Some(r"D:\Dev\quickup\main.rs"));

        let mut idx = MultiVolumeIndex::default();
        idx.set_volumes(vec![vol], true);

        let resp = idx.search(&SearchRequest {
            req_id: 1,
            query: "ext:rs main".to_string(),
            limit: 10,
            offset: 0,
            scope: SearchScope::default(),
        });
        assert_eq!(resp.items.len(), 1);
        assert_eq!(resp.items[0].full_path, r"D:\Dev\quickup\main.rs");
    }

    #[test]
    fn exact_match_on_second_drive_beats_thousands_of_loose_matches_on_first_drive() {
        let mut c_vol = VolumeIndex::new("C:", 0);
        for i in 1..=5_000u64 {
            c_vol.upsert_entry(i, 0, &format!("a_very_long_q_file_{i}_x.txt"), false);
        }
        let mut d_vol = VolumeIndex::new("D:", 0);
        d_vol.upsert_entry(1, 0, "qx", false);

        let mut idx = MultiVolumeIndex::default();
        idx.set_volumes(vec![c_vol, d_vol], false);

        let resp = idx.search(&SearchRequest {
            req_id: 2,
            query: "qx".to_string(),
            limit: 5,
            offset: 0,
            scope: SearchScope::default(),
        });
        assert_eq!(resp.items.first().map(|h| h.full_path.as_str()), Some(r"D:\qx"));
    }
}
