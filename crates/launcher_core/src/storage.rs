//! 本地业务关系库（`quickup.db`）管理模块
//!
//! 启用 SQLite WAL 模式与 `PRAGMA user_version` 幂等迁移，Phase 1 负责 Frecency 频次与关键词绑定存储。

use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// 当前数据库结构版本号
const LATEST_SCHEMA_VERSION: i32 = 1;

type UsageRecord = (i64, i64);
type PrefixBindingMap = HashMap<String, HashMap<String, UsageRecord>>;

/// 线程安全的本地 SQLite 存储封装（内置写通内存缓存，检索热路径零 SQLite 读盘）
pub struct Storage {
    conn: Mutex<Connection>,
    frecency_cache: Mutex<HashMap<String, UsageRecord>>,
    bindings_cache: Mutex<PrefixBindingMap>,
}

impl Storage {
    /// 打开磁盘数据库并自动执行 WAL 配置与表结构迁移
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建数据库父目录失败: {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("打开 SQLite 数据库失败: {}", path.display()))?;
        Self::init_connection(conn)
    }

    /// 打开内存数据库（用于单元测试）
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("打开内存 SQLite 失败")?;
        Self::init_connection(conn)
    }

    fn init_connection(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;",
        )
        .context("初始化 SQLite PRAGMA 失败")?;

        let storage = Self {
            conn: Mutex::new(conn),
            frecency_cache: Mutex::new(HashMap::new()),
            bindings_cache: Mutex::new(HashMap::new()),
        };
        storage.migrate()?;
        storage.warm_cache()?;
        Ok(storage)
    }

    /// 启动时一次性加载 Frecency 与关键词绑定至内存写通缓存
    fn warm_cache(&self) -> Result<()> {
        let conn = self.conn.lock().expect("SQLite 连接锁异常");
        {
            let mut cache = self.frecency_cache.lock().expect("Frecency 缓存锁异常");
            let mut stmt = conn.prepare("SELECT target_id, use_count, last_used_ms FROM frecency_stats")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?))
            })?;
            for row in rows {
                let (id, count, last_ms) = row?;
                cache.insert(id, (count, last_ms));
            }
        }
        {
            let mut cache = self.bindings_cache.lock().expect("绑定缓存锁异常");
            let mut stmt = conn.prepare(
                "SELECT query_prefix, target_id, hit_count, last_used_ms FROM query_bindings",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                let (prefix, id, count, last_ms) = row?;
                cache.entry(prefix).or_default().insert(id, (count, last_ms));
            }
        }
        Ok(())
    }

    /// 基于 `PRAGMA user_version` 的轻量幂等迁移
    fn migrate(&self) -> Result<()> {
        let conn = self.conn.lock().expect("SQLite 连接锁异常");
        let current: i32 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .context("读取 user_version 失败")?;

        if current < 1 {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS frecency_stats (
                    target_id TEXT PRIMARY KEY,
                    use_count INTEGER NOT NULL DEFAULT 0,
                    last_used_ms INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE IF NOT EXISTS query_bindings (
                    query_prefix TEXT NOT NULL,
                    target_id TEXT NOT NULL,
                    hit_count INTEGER NOT NULL DEFAULT 0,
                    last_used_ms INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (query_prefix, target_id)
                );
                CREATE INDEX IF NOT EXISTS idx_query_bindings_prefix
                    ON query_bindings (query_prefix);
                PRAGMA user_version = 1;",
            )
            .context("执行数据库 v1 迁移失败")?;
        }

        const { assert!(LATEST_SCHEMA_VERSION >= 1) };
        Ok(())
    }
}

impl Storage {
    /// 记录一次目标启动，同时更新全局使用频次与当前关键词绑定
    pub fn record_launch(&self, target_id: &str, query_prefix: &str) -> Result<()> {
        let now_ms = current_unix_ms();
        let normalized_prefix = query_prefix.trim().to_ascii_lowercase();
        let conn = self.conn.lock().expect("SQLite 连接锁异常");

        conn.execute(
            "INSERT INTO frecency_stats (target_id, use_count, last_used_ms)
             VALUES (?1, 1, ?2)
             ON CONFLICT(target_id) DO UPDATE SET
                 use_count = use_count + 1,
                 last_used_ms = excluded.last_used_ms",
            params![target_id, now_ms],
        )
        .context("更新 frecency_stats 失败")?;

        if !normalized_prefix.is_empty() {
            conn.execute(
                "INSERT INTO query_bindings (query_prefix, target_id, hit_count, last_used_ms)
                 VALUES (?1, ?2, 1, ?3)
                 ON CONFLICT(query_prefix, target_id) DO UPDATE SET
                     hit_count = hit_count + 1,
                     last_used_ms = excluded.last_used_ms",
                params![normalized_prefix, target_id, now_ms],
            )
            .context("更新 query_bindings 失败")?;
        }
        drop(conn);

        // 写通更新内存缓存，保证后续检索零磁盘读取即反映最新使用频次
        {
            let mut cache = self.frecency_cache.lock().expect("Frecency 缓存锁异常");
            let entry = cache.entry(target_id.to_string()).or_insert((0, 0));
            entry.0 += 1;
            entry.1 = now_ms;
        }
        if !normalized_prefix.is_empty() {
            let mut cache = self.bindings_cache.lock().expect("绑定缓存锁异常");
            let entry = cache
                .entry(normalized_prefix)
                .or_default()
                .entry(target_id.to_string())
                .or_insert((0, 0));
            entry.0 += 1;
            entry.1 = now_ms;
        }
        Ok(())
    }

    /// 一次性拉取 Frecency 综合加分映射（纯内存计算：时间衰减基础分 + 同前缀历史命中强提权）
    pub fn load_frecency_scores(&self, query_prefix: &str) -> Result<HashMap<String, i64>> {
        let now_ms = current_unix_ms();
        let normalized_prefix = query_prefix.trim().to_ascii_lowercase();
        let mut scores = HashMap::new();

        // 1. 从内存缓存读取全局使用频次并按 7 天半衰期折算时间衰减分
        {
            let cache = self.frecency_cache.lock().expect("Frecency 缓存锁异常");
            scores.reserve(cache.len());
            for (id, &(count, last_ms)) in cache.iter() {
                let freq_bonus = compute_decayed_bonus(count, last_ms, now_ms, 200);
                let recency_bonus = compute_recency_bonus(last_ms, now_ms);
                scores.insert(id.clone(), freq_bonus + recency_bonus);
            }
        }

        // 2. 若用户输入非空，对“曾在该关键词下选中过”的目标给予强提权
        if !normalized_prefix.is_empty() {
            let cache = self.bindings_cache.lock().expect("绑定缓存锁异常");
            if let Some(entries) = cache.get(&normalized_prefix) {
                for (id, &(count, last_ms)) in entries {
                    let prefix_bonus = 400 + compute_decayed_bonus(count, last_ms, now_ms, 120);
                    *scores.entry(id.clone()).or_insert(0) += prefix_bonus;
                }
            }
        }

        Ok(scores)
    }
}

/// 按 7 天半衰期计算使用频次的衰减加分
fn compute_decayed_bonus(count: i64, last_used_ms: i64, now_ms: i64, weight: i64) -> i64 {
    let age_days = ((now_ms - last_used_ms).max(0) as f64) / 86_400_000.0;
    let decay = 0.5_f64.powf(age_days / 7.0);
    let log_count = (1.0 + count.max(0) as f64).ln();
    (log_count * decay * weight as f64) as i64
}

/// 按最近使用鲜度给分（越刚打开得分越高，打破同频次平局）
fn compute_recency_bonus(last_used_ms: i64, now_ms: i64) -> i64 {
    let age_mins = ((now_ms - last_used_ms).max(0) as f64) / 60_000.0;
    (120.0 / (1.0 + age_mins / 60.0)) as i64
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frecency_records_and_boosts_matching_prefix() {
        let db = Storage::open_in_memory().expect("内存库初始化应成功");
        db.record_launch("app:vscode", "vc").expect("写入记录应成功");
        db.record_launch("app:vscode", "vc").expect("累加记录应成功");
        db.record_launch("app:notepad", "np").expect("写入记录应成功");

        let scores = db.load_frecency_scores("VC").expect("加载评分应成功");
        let vscode_score = scores.get("app:vscode").copied().unwrap_or(0);
        let notepad_score = scores.get("app:notepad").copied().unwrap_or(0);
        assert!(vscode_score > notepad_score + 300);
    }
}
