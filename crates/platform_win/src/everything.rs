//! 纯 Rust 零 DLL 的 Everything IPC v2 客户端（基于 Win32 `WM_COPYDATA`）
//!
//! 自动兼容 Everything 1.4 正式版与 1.5 Alpha 版，支持分页（`offset`/`limit`）、目录过滤与总命中数返回。

use anyhow::{Context, Result};
use std::path::PathBuf;

/// Everything IPC 常量定义（对齐官方 `everything_ipc.h`）
const EVERYTHING_IPC_COPYDATA_QUERY2W: usize = 18;
const EVERYTHING_IPC_QUERY2_REQUEST_FULL_PATH_AND_NAME: u32 = 0x0000_0004;
const EVERYTHING_IPC_SORT_NAME_ASCENDING: u32 = 1;
const EVERYTHING_IPC_FOLDER_FLAG: u32 = 0x0000_0001;
const EVERYTHING_IPC_IS_DB_LOADED: usize = 401;
const REPLY_COPYDATA_TOKEN: u32 = 0x5155_4943; // "QUIC"

/// Everything 单条命中结果
#[derive(Debug, Clone)]
pub struct EverythingHit {
    pub name: String,
    pub full_path: String,
    pub is_dir: bool,
}

/// Everything 分页检索响应
#[derive(Debug, Clone)]
pub struct EverythingSearchResult {
    pub total_hits: u64,
    pub items: Vec<EverythingHit>,
    pub has_more: bool,
}

/// Everything 运行状态快照
#[derive(Debug, Clone, Copy, Default)]
pub struct EverythingStatus {
    pub running: bool,
    pub db_loaded: bool,
}

#[repr(C)]
struct EverythingIpcQuery2 {
    reply_hwnd: u32,
    reply_copydata_message: u32,
    search_flags: u32,
    offset: u32,
    max_results: u32,
    request_flags: u32,
    sort_type: u32,
}

#[repr(C)]
struct EverythingIpcList2 {
    totitems: u32,
    numitems: u32,
    offset: u32,
    request_flags: u32,
    sort_type: u32,
}

#[repr(C)]
struct EverythingIpcItem2 {
    flags: u32,
    data_offset: u32,
}

/// 探测本机常见位置中是否存在 `Everything.exe`
pub fn detect_everything_exe(configured_path: &str) -> Option<PathBuf> {
    let trimmed = configured_path.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut candidates = vec![
        PathBuf::from(r"C:\Program Files\Everything\Everything.exe"),
        PathBuf::from(r"C:\Program Files (x86)\Everything\Everything.exe"),
        PathBuf::from(r"C:\Program Files\Everything 1.5a\Everything64.exe"),
        PathBuf::from(r"D:\Apps\Scoop\apps\everything\current\Everything.exe"),
    ];
    if let Ok(home) = std::env::var("USERPROFILE") {
        let base = PathBuf::from(home);
        candidates.push(base.join(r"scoop\apps\everything\current\Everything.exe"));
        candidates.push(base.join(r"AppData\Local\Programs\Everything\Everything.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// 解析 Everything IPC v2 响应二进制缓冲区为结构化结果（独立纯函数，便于单元测试）
pub fn parse_list2_payload(bytes: &[u8]) -> Result<EverythingSearchResult> {
    let header_size = std::mem::size_of::<EverythingIpcList2>();
    let item_size = std::mem::size_of::<EverythingIpcItem2>();
    anyhow::ensure!(bytes.len() >= header_size, "Everything 响应头长度不足");

    let header = unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const EverythingIpcList2) };
    let num = header.numitems as usize;
    let items_end = header_size
        .checked_add(num.saturating_mul(item_size))
        .context("Everything 响应条目数溢出")?;
    anyhow::ensure!(bytes.len() >= items_end, "Everything 响应体被截断");

    let mut items = Vec::with_capacity(num);
    for i in 0..num {
        let item_ptr = unsafe { bytes.as_ptr().add(header_size + i * item_size) };
        let item = unsafe { std::ptr::read_unaligned(item_ptr as *const EverythingIpcItem2) };
        let data_off = item.data_offset as usize;
        if data_off + 4 > bytes.len() {
            continue;
        }
        let char_len = u32::from_le_bytes(bytes[data_off..data_off + 4].try_into().unwrap()) as usize;
        let str_start = data_off + 4;
        let byte_len = char_len.saturating_mul(2);
        if str_start + byte_len > bytes.len() {
            continue;
        }
        let mut utf16 = Vec::with_capacity(char_len);
        for chunk in bytes[str_start..str_start + byte_len].chunks_exact(2) {
            utf16.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        let full_path = String::from_utf16_lossy(&utf16);
        if full_path.is_empty() {
            continue;
        }
        let name = full_path
            .rsplit('\\')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&full_path)
            .to_string();
        let is_dir = (item.flags & EVERYTHING_IPC_FOLDER_FLAG) != 0;
        items.push(EverythingHit {
            name,
            full_path,
            is_dir,
        });
    }

    let total_hits = header.totitems as u64;
    let has_more = (header.offset as u64).saturating_add(items.len() as u64) < total_hits;
    Ok(EverythingSearchResult {
        total_hits,
        items,
        has_more,
    })
}

/// 检测本机 Everything 1.4 / 1.5 是否在线且数据库已加载就绪
pub fn query_everything_status() -> EverythingStatus {
    #[cfg(windows)]
    {
        let Some(hwnd) = find_everything_hwnd() else {
            return EverythingStatus::default();
        };
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_USER,
        };
        let mut out: usize = 0;
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_USER,
                WPARAM(EVERYTHING_IPC_IS_DB_LOADED),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                150,
                Some(&mut out),
            )
        };
        EverythingStatus {
            running: true,
            db_loaded: ok.0 != 0 && out != 0,
        }
    }
    #[cfg(not(windows))]
    {
        EverythingStatus::default()
    }
}

/// 通过 Win32 `WM_COPYDATA` 向本机 Everything 发起分页检索（支持目录与多扩展名分类过滤）
pub fn query_everything(
    query: &str,
    offset: usize,
    limit: usize,
    dirs_only: bool,
    extensions: &[String],
) -> Result<EverythingSearchResult> {
    #[cfg(windows)]
    {
        query_everything_win(query, offset, limit, dirs_only, extensions)
    }
    #[cfg(not(windows))]
    {
        let _ = (query, offset, limit, dirs_only, extensions);
        anyhow::bail!("Everything IPC 仅支持 Windows 平台")
    }
}

#[cfg(windows)]
fn find_everything_hwnd() -> Option<windows::Win32::Foundation::HWND> {
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    use windows::core::{PCWSTR, w};

    for class_name in [
        w!("EVERYTHING_TASKBAR_NOTIFICATION"),
        w!("EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)"),
    ] {
        if let Ok(hwnd) = unsafe { FindWindowW(class_name, PCWSTR::null()) } {
            if !hwnd.0.is_null() {
                return Some(hwnd);
            }
        }
    }
    None
}

#[cfg(windows)]
fn query_everything_win(
    query: &str,
    offset: usize,
    limit: usize,
    dirs_only: bool,
    extensions: &[String],
) -> Result<EverythingSearchResult> {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::sync::Once;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_MESSAGE, MSG,
        PM_REMOVE, PeekMessageW, RegisterClassW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
        TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COPYDATA, WNDCLASSW,
    };
    use windows::core::{PCWSTR, w};

    thread_local! {
        static REPLY_RESULT: RefCell<Option<Result<EverythingSearchResult>>> = const { RefCell::new(None) };
    }
    static REGISTER_ONCE: Once = Once::new();
    const REPLY_CLASS: PCWSTR = w!("QuickUpEverythingReplyWnd");

    unsafe extern "system" fn reply_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_COPYDATA {
            let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
            if cds.dwData == REPLY_COPYDATA_TOKEN as usize && !cds.lpData.is_null() {
                let slice = unsafe {
                    std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)
                };
                let parsed = parse_list2_payload(slice);
                REPLY_RESULT.with(|slot| *slot.borrow_mut() = Some(parsed));
                return LRESULT(1);
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    let target_hwnd = find_everything_hwnd().context("本机 Everything 未运行")?;
    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }?.into();
    REGISTER_ONCE.call_once(|| {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(reply_wnd_proc),
            hInstance: hinstance,
            lpszClassName: REPLY_CLASS,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }
    });

    let reply_hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            REPLY_CLASS,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance),
            None,
        )
    }
    .context("创建 Everything IPC 回调消息窗失败")?;

    // 拼接 Everything 原生查询词（支持 folder: 与 ext:pdf;docx;md 多扩展名分类过滤）
    let mut parts = Vec::new();
    if dirs_only && !query.to_ascii_lowercase().contains("folder:") {
        parts.push("folder:".to_string());
    }
    if !extensions.is_empty() {
        let joined = extensions
            .iter()
            .map(|e| e.trim().trim_start_matches('.'))
            .filter(|e| !e.is_empty())
            .collect::<Vec<_>>()
            .join(";");
        if !joined.is_empty() {
            parts.push(format!("ext:{joined}"));
        }
    }
    let trimmed = query.trim();
    if !trimmed.is_empty() {
        parts.push(trimmed.to_string());
    }
    let effective_query = parts.join(" ");

    let query_u16: Vec<u16> = effective_query.encode_utf16().chain(Some(0)).collect();
    let header = EverythingIpcQuery2 {
        reply_hwnd: reply_hwnd.0 as usize as u32,
        reply_copydata_message: REPLY_COPYDATA_TOKEN,
        search_flags: 0,
        offset: offset as u32,
        max_results: limit.max(1) as u32,
        request_flags: EVERYTHING_IPC_QUERY2_REQUEST_FULL_PATH_AND_NAME,
        sort_type: EVERYTHING_IPC_SORT_NAME_ASCENDING,
    };

    let mut payload = Vec::with_capacity(std::mem::size_of::<EverythingIpcQuery2>() + query_u16.len() * 2);
    let header_bytes = unsafe {
        std::slice::from_raw_parts(
            &header as *const _ as *const u8,
            std::mem::size_of::<EverythingIpcQuery2>(),
        )
    };
    payload.extend_from_slice(header_bytes);
    for ch in query_u16 {
        payload.extend_from_slice(&ch.to_le_bytes());
    }

    let cds = COPYDATASTRUCT {
        dwData: EVERYTHING_IPC_COPYDATA_QUERY2W,
        cbData: payload.len() as u32,
        lpData: payload.as_mut_ptr() as *mut c_void,
    };

    REPLY_RESULT.with(|slot| *slot.borrow_mut() = None);
    let mut sent_ok = 0usize;
    let send_res = unsafe {
        SendMessageTimeoutW(
            target_hwnd,
            WM_COPYDATA,
            WPARAM(reply_hwnd.0 as usize),
            LPARAM(&cds as *const _ as isize),
            SMTO_ABORTIFHUNG,
            400,
            Some(&mut sent_ok),
        )
    };

    let deadline = Instant::now() + Duration::from_millis(450);
    let mut result = None;
    if send_res.0 != 0 {
        let mut msg = MSG::default();
        while Instant::now() < deadline {
            if let Some(res) = REPLY_RESULT.with(|slot| slot.borrow_mut().take()) {
                result = Some(res);
                break;
            }
            while unsafe { PeekMessageW(&mut msg, Some(reply_hwnd), 0, 0, PM_REMOVE) }.as_bool() {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if let Some(res) = REPLY_RESULT.with(|slot| slot.borrow_mut().take()) {
                result = Some(res);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    unsafe {
        let _ = DestroyWindow(reply_hwnd);
    }

    result.unwrap_or_else(|| anyhow::bail!("等待 Everything 检索响应超时"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_everything_list2_binary_payload() {
        let path_u16: Vec<u16> = r"D:\Dev\quickup\Cargo.toml".encode_utf16().collect();
        let data_offset = (std::mem::size_of::<EverythingIpcList2>()
            + std::mem::size_of::<EverythingIpcItem2>()) as u32;

        let mut buf = Vec::new();
        // header: totitems=5, numitems=1, offset=0, request_flags=4, sort_type=1
        for v in [5u32, 1, 0, 4, 1] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        // item: flags=0 (file), data_offset
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&data_offset.to_le_bytes());
        // string: len + utf16 + nul
        buf.extend_from_slice(&(path_u16.len() as u32).to_le_bytes());
        for c in &path_u16 {
            buf.extend_from_slice(&c.to_le_bytes());
        }
        buf.extend_from_slice(&0u16.to_le_bytes());

        let parsed = parse_list2_payload(&buf).expect("解析 Everything LIST2 应成功");
        assert_eq!(parsed.total_hits, 5);
        assert!(parsed.has_more);
        assert_eq!(parsed.items.len(), 1);
        assert_eq!(parsed.items[0].name, "Cargo.toml");
        assert_eq!(parsed.items[0].full_path, r"D:\Dev\quickup\Cargo.toml");
        assert!(!parsed.items[0].is_dir);
    }
}
