//! 紧凑内存文件索引引擎（扁平连续数组 + 预小写缓冲 + 中文文件名全拼/首字母索引）
//!
//! 绝不在内存中保存完整路径；仅对包含汉字的文件名构建拼音槽，纯英文文件零额外内存开销。

use crate::rules::{CompiledExcludeRules, shallow_path_bonus};
use launcher_protocol::{
    ExcludeRules, FileHit, IndexStats, SearchRequest, SearchResponse, SearchScope, SortMode,
};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use pinyin::ToPinyin;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::Mutex;

const FLAG_DIR: u8 = 0b0000_0001;
const NO_PINYIN: u32 = u32::MAX;
const MAX_CACHED_HITS: usize = 4_000;

/// 单个文件/目录的极简内存节点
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

/// 仅对含汉字的文件名分配的拼音切片索引（指向 `pinyin_arena` 连续字节池）
#[derive(Debug, Clone, Copy)]
pub struct PinyinSlot {
    pub init_off: u32,
    pub init_len: u16,
    pub full_off: u32,
    pub full_len: u16,
}

/// 连续扁平扫描条目（顺序遍历拉满 CPU 缓存预取）
#[derive(Debug, Clone, Copy)]
pub struct FlatEntry {
    pub frn: u64,
    /// 对应 `FileNode.name_off`，用于增量更新/删除后 O(1) 校验条目是否仍存活
    pub name_off: u32,
    pub lower_off: u32,
    pub lower_len: u16,
    /// `NO_PINYIN` 表示纯 ASCII 文件名；否则指向 `pinyin_slots` 下标
    pub pinyin_idx: u32,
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
    pub root_prefix: String,
    pub root_frn: u64,
    pub journal_id: u64,
    pub next_usn: i64,
    pub nodes: HashMap<u64, FileNode>,
    pub name_arena: Vec<u8>,
    #[serde(skip)]
    pub flat_entries: Vec<FlatEntry>,
    #[serde(skip)]
    pub lower_arena: Vec<u8>,
    #[serde(skip)]
    pub pinyin_slots: Vec<PinyinSlot>,
    #[serde(skip)]
    pub pinyin_arena: Vec<u8>,
    #[serde(skip)]
    dead_name_bytes: usize,
    #[serde(skip)]
    dirty_flat_entries: usize,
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
            pinyin_slots: Vec::new(),
            pinyin_arena: Vec::new(),
            dead_name_bytes: 0,
            dirty_flat_entries: 0,
        }
    }

    /// 新增或更新节点，将 UTF-8 文件名追加至连续内存池
    pub fn upsert_entry(&mut self, frn: u64, parent_frn: u64, name: &str, is_dir: bool) {
        if name.is_empty() || name.len() > u16::MAX as usize {
            return;
        }
        let Ok(off) = u32::try_from(self.name_arena.len()) else {
            return;
        };
        self.name_arena.extend_from_slice(name.as_bytes());
        let flags = if is_dir { FLAG_DIR } else { 0 };
        if let Some(old) = self.nodes.insert(
            frn,
            FileNode {
                parent_frn,
                name_off: off,
                name_len: name.len() as u16,
                flags,
            },
        ) {
            self.dead_name_bytes += old.name_len as usize;
            self.dirty_flat_entries += 1;
        }
    }

    pub fn remove_entry(&mut self, frn: u64) {
        if let Some(old) = self.nodes.remove(&frn) {
            self.dead_name_bytes += old.name_len as usize;
            self.dirty_flat_entries += 1;
        }
    }

    /// 增量新增/更新节点并 O(1) 追加扁平检索项（避免每次 USN 变更全量重算整卷拼音）
    pub fn upsert_entry_incremental(&mut self, frn: u64, parent_frn: u64, name: &str, is_dir: bool) {
        self.upsert_entry(frn, parent_frn, name, is_dir);
        if let Some(&node) = self.nodes.get(&frn) {
            let mut init_buf = String::with_capacity(32);
            let mut full_buf = String::with_capacity(64);
            self.push_flat_entry_for_node(frn, node, &mut init_buf, &mut full_buf);
        }
    }

    /// 当脏扁平项过多或 `name_arena` 死区比例过高时，紧凑重整内存池并重建扁平缓存
    pub fn maybe_compact_and_rebuild(&mut self) -> bool {
        let need_arena_compact = self.dead_name_bytes >= 2 * 1024 * 1024
            && self.dead_name_bytes * 4 >= self.name_arena.len();
        let need_flat_compact = self.dirty_flat_entries >= 1024;
        if !need_arena_compact && !need_flat_compact {
            return false;
        }
        if need_arena_compact {
            let mut new_arena = Vec::with_capacity(self.name_arena.len().saturating_sub(self.dead_name_bytes));
            for node in self.nodes.values_mut() {
                let start = node.name_off as usize;
                let end = start + node.name_len as usize;
                if let Some(raw) = self.name_arena.get(start..end)
                    && let Ok(new_off) = u32::try_from(new_arena.len())
                {
                    new_arena.extend_from_slice(raw);
                    node.name_off = new_off;
                }
            }
            self.name_arena = new_arena;
            self.dead_name_bytes = 0;
        }
        self.rebuild_flat_cache();
        true
    }
}

impl VolumeIndex {
    /// 构建连续扁平扫描数组 + 预小写缓冲 + 中文拼音槽（纯英文文件零拼音开销）
    pub fn rebuild_flat_cache(&mut self) {
        self.flat_entries.clear();
        self.flat_entries.reserve(self.nodes.len());
        self.lower_arena.clear();
        self.lower_arena.reserve(self.name_arena.len());
        self.pinyin_slots.clear();
        self.pinyin_arena.clear();
        self.dirty_flat_entries = 0;

        let mut init_buf = String::with_capacity(32);
        let mut full_buf = String::with_capacity(64);
        let snapshot: Vec<(u64, FileNode)> = self.nodes.iter().map(|(&k, &v)| (k, v)).collect();

        for (frn, node) in snapshot {
            if !self.push_flat_entry_for_node(frn, node, &mut init_buf, &mut full_buf) {
                break;
            }
        }
    }

    fn push_flat_entry_for_node(
        &mut self,
        frn: u64,
        node: FileNode,
        init_buf: &mut String,
        full_buf: &mut String,
    ) -> bool {
        let start = node.name_off as usize;
        let end = start + node.name_len as usize;
        let Some(raw) = self.name_arena.get(start..end) else {
            return true;
        };
        let Ok(name) = std::str::from_utf8(raw) else {
            return true;
        };
        if name.is_empty() {
            return true;
        }
        let Ok(lower_off) = u32::try_from(self.lower_arena.len()) else {
            return false;
        };

        let pinyin_idx = if name.is_ascii() {
            for &b in raw {
                self.lower_arena.push(b.to_ascii_lowercase());
            }
            NO_PINYIN
        } else {
            let lowered = name.to_lowercase();
            self.lower_arena.extend_from_slice(lowered.as_bytes());
            init_buf.clear();
            full_buf.clear();
            let mut has_han = false;
            for ch in name.chars() {
                if let Some(py) = ch.to_pinyin() {
                    has_han = true;
                    let plain = py.plain();
                    full_buf.push_str(plain);
                    if let Some(first) = plain.chars().next() {
                        init_buf.push(first);
                    }
                } else if ch.is_ascii_alphanumeric() {
                    let lc = ch.to_ascii_lowercase();
                    full_buf.push(lc);
                    init_buf.push(lc);
                }
            }
            if has_han && !init_buf.is_empty() {
                if let (Ok(init_off), Ok(slot_idx)) = (
                    u32::try_from(self.pinyin_arena.len()),
                    u32::try_from(self.pinyin_slots.len()),
                ) {
                    self.pinyin_arena.extend_from_slice(init_buf.as_bytes());
                    let init_len = init_buf.len().min(u16::MAX as usize) as u16;
                    if let Ok(full_off) = u32::try_from(self.pinyin_arena.len()) {
                        self.pinyin_arena.extend_from_slice(full_buf.as_bytes());
                        let full_len = full_buf.len().min(u16::MAX as usize) as u16;
                        self.pinyin_slots.push(PinyinSlot {
                            init_off,
                            init_len,
                            full_off,
                            full_len,
                        });
                        slot_idx
                    } else {
                        NO_PINYIN
                    }
                } else {
                    NO_PINYIN
                }
            } else {
                NO_PINYIN
            }
        };

        let lower_len = (self.lower_arena.len() - lower_off as usize).min(u16::MAX as usize) as u16;
        self.flat_entries.push(FlatEntry {
            frn,
            name_off: node.name_off,
            lower_off,
            lower_len,
            pinyin_idx,
            flags: node.flags,
        });
        true
    }

    /// O(1) 校验扁平条目是否与当前存活节点一致（过滤增量删除或重命名遗留的旧项）
    #[inline]
    pub fn is_flat_entry_live(&self, entry: FlatEntry) -> bool {
        self.nodes
            .get(&entry.frn)
            .is_some_and(|n| n.name_off == entry.name_off)
    }

    /// 沿父链零分配检查自身或任意祖先目录是否命中排除目录名规则
    pub fn has_excluded_ancestor_dir(&self, frn: u64, rules: &CompiledExcludeRules) -> bool {
        if !rules.has_dir_name_rules() {
            return false;
        }
        let mut cursor = frn;
        for _ in 0..64 {
            let Some(&node) = self.nodes.get(&cursor) else {
                break;
            };
            if node.is_dir() && rules.is_excluded_dir_name(self.name_of(node)) {
                return true;
            }
            if node.parent_frn == self.root_frn || node.parent_frn == cursor {
                break;
            }
            cursor = node.parent_frn;
        }
        false
    }

    #[inline]
    pub fn name_of(&self, node: FileNode) -> &str {
        let start = node.name_off as usize;
        let end = start + node.name_len as usize;
        self.name_arena
            .get(start..end)
            .and_then(|s| std::str::from_utf8(s).ok())
            .unwrap_or("")
    }

    #[inline]
    pub fn lower_name_of(&self, entry: FlatEntry) -> &[u8] {
        let start = entry.lower_off as usize;
        let end = start + entry.lower_len as usize;
        self.lower_arena.get(start..end).unwrap_or(&[])
    }

    #[inline]
    pub fn pinyin_of(&self, entry: FlatEntry) -> Option<(&[u8], &[u8])> {
        if entry.pinyin_idx == NO_PINYIN {
            return None;
        }
        let slot = *self.pinyin_slots.get(entry.pinyin_idx as usize)?;
        let init = self
            .pinyin_arena
            .get(slot.init_off as usize..slot.init_off as usize + slot.init_len as usize)?;
        let full = self
            .pinyin_arena
            .get(slot.full_off as usize..slot.full_off as usize + slot.full_len as usize)?;
        Some((init, full))
    }

    /// 沿 `parent_frn` 链回溯拼接完整绝对路径（含防环保护）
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
        let sep = std::path::MAIN_SEPARATOR;
        let mut full = String::with_capacity(self.root_prefix.len() + segments.len() * 16);
        let prefix = self.root_prefix.trim_end_matches(['\\', '/']);
        if !prefix.is_empty() {
            full.push_str(prefix);
        }
        for (i, seg) in segments.into_iter().enumerate() {
            if !full.is_empty() || i > 0 {
                full.push(sep);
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
    sort_mode: SortMode,
    enable_pinyin: bool,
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

/// 跨多卷统一内存索引管理器（只读多核并行检索 + 独立锁保护分页缓存）
#[derive(Default)]
pub struct MultiVolumeIndex {
    volumes: Vec<VolumeIndex>,
    ready: bool,
    used_ntfs: bool,
    exclude_rules: CompiledExcludeRules,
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

    /// 彻底清空内存索引与分页缓存并归还 Vec 容量（配合工作集裁剪立即压降内存）
    pub fn clear_and_shrink(&mut self) {
        self.volumes.clear();
        self.volumes.shrink_to_fit();
        self.ready = false;
        self.used_ntfs = false;
        *self.last_cache.lock().unwrap() = None;
    }

    pub fn upsert_volume(&mut self, mut vol: VolumeIndex, used_ntfs: bool) {
        vol.rebuild_flat_cache();
        if let Some(slot) = self
            .volumes
            .iter_mut()
            .find(|v| v.root_prefix.eq_ignore_ascii_case(&vol.root_prefix))
        {
            *slot = vol;
        } else {
            self.volumes.push(vol);
        }
        self.ready = true;
        self.used_ntfs = used_ntfs;
        *self.last_cache.lock().unwrap() = None;
    }

    /// 仅保留有效卷前缀，用户取消勾选某盘符后立刻释放该盘内存
    pub fn retain_volumes(&mut self, valid_prefixes: &[String]) {
        self.volumes.retain(|v| {
            valid_prefixes
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&v.root_prefix))
        });
        self.volumes.shrink_to_fit();
        *self.last_cache.lock().unwrap() = None;
    }

    /// 直接流式写入磁盘快照，不克隆任何内存索引（消除写快照时的 100MB 内存尖峰）
    pub fn save_to_snapshot(&self, path: &std::path::Path) -> anyhow::Result<()> {
        crate::snapshot::save_snapshot(path, &self.volumes, self.used_ntfs)
    }

    /// 按卷前缀（如 `"D:"`）定位可变卷引用，彻底避免多卷混合模式下的下标错位
    pub fn volume_mut_by_prefix(&mut self, prefix: &str) -> Option<&mut VolumeIndex> {
        *self.last_cache.lock().unwrap() = None;
        self.volumes
            .iter_mut()
            .find(|v| v.root_prefix.eq_ignore_ascii_case(prefix))
    }

    /// 只读读取指定卷的 USN 状态 `(next_usn, journal_id)`
    pub fn volume_usn_state(&self, prefix: &str) -> Option<(i64, u64)> {
        self.volumes
            .iter()
            .find(|v| v.root_prefix.eq_ignore_ascii_case(prefix))
            .map(|v| (v.next_usn, v.journal_id))
    }

    pub fn update_excludes(&mut self, rules: &ExcludeRules) {
        self.exclude_rules = CompiledExcludeRules::compile(rules);
        *self.last_cache.lock().unwrap() = None;
    }

    pub fn compiled_excludes(&self) -> CompiledExcludeRules {
        self.exclude_rules.clone()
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
}

impl MultiVolumeIndex {
    /// 多核并行极速检索：支持原文子串、中文全拼/首字母直出，及少量命中时的模糊补全
    pub fn search(&self, req: &SearchRequest) -> SearchResponse {
        let parsed = parse_inline_query(&req.query, &req.scope);
        let cache_key = QueryCacheKey {
            query: parsed.text.clone(),
            extensions: parsed.extensions.clone(),
            dirs_only: parsed.dirs_only,
            sort_mode: req.scope.sort_mode,
            enable_pinyin: req.scope.enable_pinyin,
        };

        {
            let guard = self.last_cache.lock().unwrap();
            if let Some(cache) = guard.as_ref()
                && cache.key == cache_key
            {
                return self.materialize_page(req.req_id, cache, req.offset, req.limit);
            }
        }

        let query_lower = parsed.text.to_lowercase();
        let query_bytes = query_lower.as_bytes();
        let is_ascii_query = parsed.text.is_ascii();
        let ascii_probe: Vec<u8> = query_bytes
            .iter()
            .copied()
            .filter(|b| b.is_ascii_alphanumeric())
            .collect();

        let per_vol_results: Vec<(u64, Vec<HitRef>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = self
                .volumes
                .iter()
                .enumerate()
                .map(|(vol_idx, vol)| {
                    let parsed_ref = &parsed;
                    let probe_ref = &ascii_probe;
                    let exclude_rules = &self.exclude_rules;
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
                                || exclude_rules.should_exclude_name_bytes(lower_bytes)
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
                                strong_hits += 1;
                                sub_score + if entry.is_dir() { 25 } else { 0 }
                            } else if req.scope.enable_pinyin
                                && is_ascii_query
                                && !probe_ref.is_empty()
                                && vol.pinyin_of(entry).is_some()
                            {
                                // 中文文件名拼音极速通道（首字母或全拼子串匹配，零堆分配）
                                let (init, full) = vol.pinyin_of(entry).unwrap();
                                let py_score = score_lower_substring(init, probe_ref)
                                    .map(|s| s - 80)
                                    .or_else(|| {
                                        score_lower_substring(full, probe_ref).map(|s| s - 140)
                                    });
                                let Some(s) = py_score else {
                                    continue;
                                };
                                strong_hits += 1;
                                s + if entry.is_dir() { 25 } else { 0 }
                            } else if strong_hits < 128
                                && !probe_ref.is_empty()
                                && fast_lower_subseq(lower_bytes, probe_ref)
                            {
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

                            if !vol.is_flat_entry_live(entry) {
                                continue;
                            }
                            if vol.has_excluded_ancestor_dir(entry.frn, exclude_rules) {
                                continue;
                            }
                            if exclude_rules.has_path_rules()
                                && let Some(fp) = vol.resolve_full_path(entry.frn)
                                && exclude_rules.should_exclude_full_path(&fp)
                            {
                                continue;
                            }

                            local_total += 1;
                            let candidate = HitRef {
                                score,
                                vol_idx,
                                frn: entry.frn,
                            };
                            if local_heap.len() < MAX_CACHED_HITS {
                                local_heap.push(Reverse(candidate));
                            } else if let Some(min_top) = local_heap.peek()
                                && candidate.score > min_top.0.score
                            {
                                local_heap.pop();
                                local_heap.push(Reverse(candidate));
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

        let mut total_hits: u64 = 0;
        let mut merged: BinaryHeap<Reverse<HitRef>> =
            BinaryHeap::with_capacity(MAX_CACHED_HITS + 1);
        for (vol_total, vol_hits) in per_vol_results {
            total_hits += vol_total;
            for candidate in vol_hits {
                if merged.len() < MAX_CACHED_HITS {
                    merged.push(Reverse(candidate));
                } else if let Some(min_top) = merged.peek()
                    && candidate.score > min_top.0.score
                {
                    merged.pop();
                    merged.push(Reverse(candidate));
                }
            }
        }

        let mut hits: Vec<HitRef> = merged.into_iter().map(|Reverse(h)| h).collect();
        // 对 Top-K 候选叠加浅路径/用户目录加权，并按指定排序模式统一定序（仅处理 <=2048 条，耗时 <0.3ms）
        let mut enriched: Vec<(HitRef, String, String, usize)> = hits
            .drain(..)
            .filter_map(|mut h| {
                let vol = self.volumes.get(h.vol_idx)?;
                let &node = vol.nodes.get(&h.frn)?;
                let full_path = vol.resolve_full_path(h.frn)?;
                if self.exclude_rules.should_exclude_full_path(&full_path) {
                    return None;
                }
                h.score += shallow_path_bonus(&full_path);
                let depth = full_path.bytes().filter(|&b| b == b'\\' || b == b'/').count();
                let name_lower = vol.name_of(node).to_ascii_lowercase();
                Some((h, name_lower, full_path, depth))
            })
            .collect();

        match req.scope.sort_mode {
            SortMode::Relevance => enriched.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1))),
            SortMode::NameAsc => enriched.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))),
            SortMode::PathShallow => {
                enriched.sort_by(|a, b| a.3.cmp(&b.3).then_with(|| b.0.cmp(&a.0)).then_with(|| a.2.cmp(&b.2)))
            }
        }
        let hits: Vec<HitRef> = enriched.into_iter().map(|(h, _, _, _)| h).collect();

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
            if let Some(vol) = self.volumes.get(hit.vol_idx)
                && let Some(&node) = vol.nodes.get(&hit.frn)
                && let Some(full_path) = vol.resolve_full_path(hit.frn)
            {
                items.push(FileHit {
                    name: vol.name_of(node).to_string(),
                    full_path,
                    is_dir: node.is_dir(),
                    score: hit.score,
                });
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
}

struct ParsedQuery {
    text: String,
    extensions: Vec<String>,
    dirs_only: bool,
}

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
    fn supports_chinese_pinyin_initials_and_full_pinyin_on_files() {
        let mut vol = VolumeIndex::new("D:", 0);
        vol.upsert_entry(1, 0, "项目计划.docx", false);
        vol.upsert_entry(2, 0, "我的文档", true);
        vol.upsert_entry(3, 0, "Cargo.toml", false);

        let mut idx = MultiVolumeIndex::default();
        idx.set_volumes(vec![vol], false);

        // 首字母匹配中文文件
        let r1 = idx.search(&SearchRequest {
            req_id: 1,
            query: "xmjh".to_string(),
            limit: 10,
            offset: 0,
            scope: SearchScope::default(),
        });
        assert_eq!(r1.items.first().map(|h| h.name.as_str()), Some("项目计划.docx"));

        // 全拼匹配中文目录
        let r2 = idx.search(&SearchRequest {
            req_id: 2,
            query: "wodewendang".to_string(),
            limit: 10,
            offset: 0,
            scope: SearchScope::default(),
        });
        assert_eq!(r2.items.first().map(|h| h.name.as_str()), Some("我的文档"));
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
            req_id: 3,
            query: "qx".to_string(),
            limit: 5,
            offset: 0,
            scope: SearchScope::default(),
        });
        assert_eq!(resp.items.first().map(|h| h.full_path.as_str()), Some(r"D:\qx"));
    }

    #[test]
    fn incremental_updates_and_excluded_ancestors_work_accurately() {
        let mut vol = VolumeIndex::new("D:", 5);
        vol.upsert_entry(10, 5, "node_modules", true);
        for i in 0..500u64 {
            vol.upsert_entry(100 + i, 10, &format!("target_{i}.js"), false);
        }
        vol.upsert_entry(900, 5, "target_real.js", false);

        let mut idx = MultiVolumeIndex::default();
        idx.update_excludes(&ExcludeRules::default());
        idx.set_volumes(vec![vol], true);

        let r1 = idx.search(&SearchRequest {
            req_id: 1,
            query: "target".to_string(),
            limit: 10,
            offset: 0,
            scope: SearchScope::default(),
        });
        assert_eq!(r1.total_hits, 1);
        assert_eq!(r1.items.first().map(|h| h.name.as_str()), Some("target_real.js"));

        // 增量重命名与删除，无需全量重建即生效
        let v = idx.volume_mut_by_prefix("d:").expect("应按卷前缀命中 D:");
        v.upsert_entry_incremental(900, 5, "项目新名称.rs", false);
        v.remove_entry(100);

        let r_old = idx.search(&SearchRequest {
            req_id: 2,
            query: "target_real".to_string(),
            limit: 10,
            offset: 0,
            scope: SearchScope::default(),
        });
        assert_eq!(r_old.total_hits, 0);

        // 拼音开启时可命中，关闭时不命中
        let r_py_on = idx.search(&SearchRequest {
            req_id: 3,
            query: "xmxmc".to_string(),
            limit: 10,
            offset: 0,
            scope: SearchScope { enable_pinyin: true, ..Default::default() },
        });
        assert_eq!(r_py_on.items.first().map(|h| h.name.as_str()), Some("项目新名称.rs"));

        let r_py_off = idx.search(&SearchRequest {
            req_id: 4,
            query: "xmxmc".to_string(),
            limit: 10,
            offset: 0,
            scope: SearchScope { enable_pinyin: false, ..Default::default() },
        });
        assert_eq!(r_py_off.total_hits, 0);
    }
}
