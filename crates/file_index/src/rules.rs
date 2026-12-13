//! 多模式索引排除规则引擎与浅路径权重评分
//!
//! 支持精确路径前缀、目录名称、文件后缀、通配符 Glob（`*`/`?`）及隐藏/系统目录过滤，
//! 供目录遍历阶段前置剪枝（省内存+提速）与查询阶段二次过滤共用。

use launcher_protocol::ExcludeRules;

/// 预编译小写化后的排除规则集（检索与扫描热路径零额外字符串分配）
#[derive(Debug, Clone, Default)]
pub struct CompiledExcludeRules {
    paths_lower: Vec<String>,
    dir_names_lower: Vec<String>,
    extensions_lower: Vec<String>,
    glob_patterns_lower: Vec<Vec<u8>>,
    pub ignore_hidden_and_system: bool,
}

impl CompiledExcludeRules {
    pub fn compile(rules: &ExcludeRules) -> Self {
        let normalize_path = |s: &str| {
            s.trim()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase()
        };
        Self {
            paths_lower: rules
                .paths
                .iter()
                .map(|s| normalize_path(s))
                .filter(|s| !s.is_empty())
                .collect(),
            dir_names_lower: rules
                .dir_names
                .iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
            extensions_lower: rules
                .extensions
                .iter()
                .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
            glob_patterns_lower: rules
                .glob_patterns
                .iter()
                .map(|s| s.trim().to_ascii_lowercase().into_bytes())
                .filter(|b| !b.is_empty())
                .collect(),
            ignore_hidden_and_system: rules.ignore_hidden_and_system,
        }
    }

    /// 扫描阶段判断目录是否应整棵子树剪枝跳过
    pub fn should_prune_dir(&self, name: &str, full_path: &str, is_hidden_or_sys: bool) -> bool {
        let name_lower = name.to_ascii_lowercase();
        if self.ignore_hidden_and_system
            && (is_hidden_or_sys
                || name_lower.starts_with('$')
                || matches!(
                    name_lower.as_str(),
                    "$recycle.bin"
                        | "system volume information"
                        | "windows"
                        | "winsxs"
                        | "msocache"
                        | "recovery"
                        | "perflogs"
                ))
        {
            return true;
        }
        if self.dir_names_lower.iter().any(|d| d == &name_lower) {
            return true;
        }
        if !self.paths_lower.is_empty() {
            let full_lower = full_path
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase();
            if self.matches_excluded_path(&full_lower) {
                return true;
            }
        }
        self.matches_glob(name_lower.as_bytes())
    }

    /// 判断文件或目录名是否命中后缀/通配符/隐藏排除
    #[inline]
    pub fn should_exclude_name_bytes(&self, lower_name: &[u8]) -> bool {
        if self.ignore_hidden_and_system && lower_name.starts_with(b"$") {
            return true;
        }
        if !self.extensions_lower.is_empty() && matches_any_ext(lower_name, &self.extensions_lower)
        {
            return true;
        }
        self.matches_glob(lower_name)
    }

    /// 判断单个目录名称是否命中目录名排除规则（零堆分配）
    #[inline]
    pub fn is_excluded_dir_name(&self, name: &str) -> bool {
        if self.ignore_hidden_and_system && name.starts_with('$') {
            return true;
        }
        self.dir_names_lower
            .iter()
            .any(|d| d.eq_ignore_ascii_case(name))
    }

    /// 是否配置了基于目录名的排除规则或系统隐藏目录过滤
    #[inline]
    pub fn has_dir_name_rules(&self) -> bool {
        self.ignore_hidden_and_system || !self.dir_names_lower.is_empty()
    }

    /// 是否配置了精确路径前缀排除规则
    #[inline]
    pub fn has_path_rules(&self) -> bool {
        !self.paths_lower.is_empty()
    }

    /// 完整路径回溯后检查精确路径排除与目录名排除（专用于 NTFS MFT 无剪枝全量索引）
    pub fn should_exclude_full_path(&self, full_path: &str) -> bool {
        if self.paths_lower.is_empty() && self.dir_names_lower.is_empty() {
            return false;
        }
        let lower = full_path.replace('/', "\\").to_ascii_lowercase();
        if self.matches_excluded_path(&lower) {
            return true;
        }
        if !self.dir_names_lower.is_empty() {
            for seg in lower.split('\\') {
                if self.dir_names_lower.iter().any(|d| d == seg) {
                    return true;
                }
            }
        }
        false
    }

    fn matches_excluded_path(&self, full_lower: &str) -> bool {
        self.paths_lower.iter().any(|prefix| {
            full_lower == prefix.as_str()
                || (full_lower.starts_with(prefix.as_str())
                    && full_lower.as_bytes().get(prefix.len()) == Some(&b'\\'))
        })
    }

    #[inline]
    fn matches_glob(&self, lower_name: &[u8]) -> bool {
        self.glob_patterns_lower
            .iter()
            .any(|pat| glob_match_bytes(pat, lower_name))
    }
}

/// 零堆分配扩展名匹配（`lower_name` 需为小写字节切片）
#[inline]
pub fn matches_any_ext(lower_name: &[u8], exts: &[String]) -> bool {
    let Some(dot_pos) = lower_name.iter().rposition(|&b| b == b'.') else {
        return false;
    };
    let ext = &lower_name[dot_pos + 1..];
    exts.iter().any(|e| e.as_bytes() == ext)
}

/// 零堆分配迭代式通配符匹配（支持 `*` 匹配任意长度与 `?` 匹配单字节，大小写需提前归一）
#[inline]
pub fn glob_match_bytes(pattern: &[u8], text: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);

    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == b'?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == b'*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == b'*' {
        pi += 1;
    }
    pi == pattern.len()
}

/// 浅路径与高价值用户目录综合加权（桌面/文档/根目录优先，深层 AppData/缓存目录降权）
pub fn shallow_path_bonus(full_path: &str) -> i64 {
    let depth = full_path.bytes().filter(|&b| b == b'\\' || b == b'/').count() as i64;
    // 深度越浅分值越高（如 D:\proj\a.rs depth=2 -> +80；10层深路径 -> 0）
    let depth_score = (10 - depth).clamp(0, 10) * 10;

    let lower = full_path.to_ascii_lowercase();
    let dir_bias = if lower.contains("\\desktop\\")
        || lower.contains("\\documents\\")
        || lower.contains("\\downloads\\")
    {
        45
    } else if lower.contains("\\appdata\\")
        || lower.contains("\\programdata\\")
        || lower.contains("\\windows\\")
        || lower.contains("\\cache\\")
        || lower.contains("\\temp\\")
    {
        -80
    } else {
        0
    };
    depth_score + dir_bias
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_mode_exclude_rules_and_glob_work() {
        let rules = ExcludeRules {
            paths: vec![r"D:\Temp".to_string()],
            dir_names: vec!["node_modules".to_string(), ".git".to_string()],
            extensions: vec!["tmp".to_string(), ".log".to_string()],
            glob_patterns: vec!["~$*".to_string(), "*.min.js".to_string()],
            ignore_hidden_and_system: true,
        };
        let compiled = CompiledExcludeRules::compile(&rules);

        assert!(compiled.should_prune_dir("node_modules", r"D:\Proj\node_modules", false));
        assert!(compiled.should_prune_dir("Temp", r"D:\Temp", false));
        assert!(!compiled.should_prune_dir("Template", r"D:\Template", false));
        assert!(compiled.should_exclude_name_bytes(b"~$report.docx"));
        assert!(compiled.should_exclude_name_bytes(b"bundle.min.js"));
        assert!(compiled.should_exclude_name_bytes(b"debug.log"));
        assert!(!compiled.should_exclude_name_bytes(b"main.rs"));
    }

    #[test]
    fn shallow_user_path_beats_deep_appdata_cache() {
        let desk = shallow_path_bonus(r"C:\Users\me\Desktop\report.docx");
        let deep = shallow_path_bonus(r"C:\Users\me\AppData\Local\Vendor\Cache\v1\a\b\report.docx");
        assert!(desk > deep + 80);
    }
}
