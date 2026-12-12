#![windows_subsystem = "windows"]
//! QuickUp Windows 图形化安装与卸载向导（v1.0.1）
//!
//! 纯原生 Win32 现代控件界面（ComCtl32 v6 + PerMonitorV2 High-DPI + 微软雅黑字体），
//! 全程无黑框，支持自定义安装路径浏览、服务/快捷方式复选框配置、实时进度条与静默参数 `--silent`。

mod ops;

use ops::{APP_VERSION, InstallOptions, default_install_dir, pick_install_folder, to_wide};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::thread;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DeleteObject,
    DrawTextW, EndPaint, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY,
    FillRect, GetDC, GetDeviceCaps, GetSysColorBrush, HBRUSH, HFONT, LOGPIXELSX, PAINTSTRUCT,
    ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    ICC_PROGRESS_CLASS, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
    PBM_SETPOS, PBM_SETRANGE32, PROGRESS_CLASSW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CS_HREDRAW,
    CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, GetSystemMetrics, GetWindowTextLengthW, GetWindowTextW,
    IDC_ARROW, LoadCursorW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MSG, MessageBoxW,
    PostMessageW, PostQuitMessage, RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW,
    SendMessageW, SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_APP, WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DESTROY, WM_PAINT, WM_SETFONT, WNDCLASSEXW,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE,
};
use windows::core::PCWSTR;

const ID_PATH_EDIT: usize = 101;
const ID_BROWSE_BTN: usize = 102;
const ID_CHK_SERVICE: usize = 103;
const ID_CHK_STARTMENU: usize = 104;
const ID_CHK_DESKTOP: usize = 105;
const ID_CHK_LAUNCH: usize = 106;
const ID_ACTION_BTN: usize = 107;
const ID_CANCEL_BTN: usize = 108;

const WM_APP_PROGRESS: u32 = WM_APP + 10;
const WM_APP_DONE: u32 = WM_APP + 11;

struct UiState {
    uninstall_mode: bool,
    busy: bool,
    finished: bool,
    dpi: i32,
    hwnd: HWND,
    path_edit: HWND,
    browse_btn: HWND,
    chk_service: HWND,
    chk_startmenu: HWND,
    chk_desktop: HWND,
    chk_launch: HWND,
    progress_bar: HWND,
    status_label: HWND,
    action_btn: HWND,
    cancel_btn: HWND,
    font_ui: HFONT,
    font_title: HFONT,
    font_sub: HFONT,
    pending_status: String,
    done_result: Option<Result<(), String>>,
}

// 仅在单一 Win32 UI 线程与后台进度通知间同步极少量状态
unsafe impl Send for UiState {}

static UI: OnceLock<Mutex<UiState>> = OnceLock::new();

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let silent = args.iter().any(|a| a.eq_ignore_ascii_case("--silent") || a.eq_ignore_ascii_case("/S"));
    let exe_is_uninstaller = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()))
        .is_some_and(|n| n.contains("uninstall"));
    let uninstall_mode = exe_is_uninstaller
        || args.iter().any(|a| a.eq_ignore_ascii_case("--uninstall") || a.eq_ignore_ascii_case("/uninstall"));

    if silent {
        let res = if uninstall_mode {
            ops::run_uninstall(|_, _| {})
        } else {
            ops::run_install(
                &InstallOptions {
                    install_dir: default_install_dir(),
                    install_service: true,
                    create_start_menu: true,
                    create_desktop: true,
                    launch_after: false,
                },
                |_, _| {},
            )
        };
        if res.is_err() {
            std::process::exit(1);
        }
        return;
    }

    run_gui(uninstall_mode);
}

fn s(val: i32, dpi: i32) -> i32 {
    (val * dpi) / 96
}

fn create_font(height_pt: i32, weight: i32, dpi: i32) -> HFONT {
    let face = to_wide("Microsoft YaHei UI");
    let mut name = [0u16; 32];
    let n = face.len().min(32);
    name[..n].copy_from_slice(&face[..n]);
    unsafe {
        CreateFontW(
            -s(height_pt, dpi),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            FONT_CHARSET(1),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(5),
            0,
            PCWSTR(name.as_ptr()),
        )
    }
}

fn run_gui(uninstall_mode: bool) {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);

        let hdc_screen = GetDC(None);
        let dpi = if !hdc_screen.is_invalid() {
            let d = GetDeviceCaps(Some(hdc_screen), LOGPIXELSX);
            let _ = ReleaseDC(None, hdc_screen);
            d.max(96)
        } else {
            96
        };
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = to_wide("NookloomQuickUpSetupWnd");
        // 等价于 Win32 MAKEINTRESOURCEW(1)，加载嵌入的 1 号品牌图标资源
        let hicon = windows::Win32::UI::WindowsAndMessaging::LoadIconW(
            Some(hinst),
            PCWSTR(std::ptr::without_provenance::<u16>(1)),
        )
        .unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            hIcon: hicon,
            hIconSm: hicon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(windows::Win32::Graphics::Gdi::COLOR_WINDOW),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let w = s(560, dpi);
        let h = s(if uninstall_mode { 315 } else { 425 }, dpi);
        let sx = GetSystemMetrics(SM_CXSCREEN);
        let sy = GetSystemMetrics(SM_CYSCREEN);
        let x = ((sx - w) / 2).max(0);
        let y = ((sy - h) / 2).max(0);

        let title = if uninstall_mode {
            format!("卸载 QuickUp v{APP_VERSION}")
        } else {
            format!("QuickUp v{APP_VERSION} 安装向导")
        };
        let title_w = to_wide(&title);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            style,
            x, y, w, h,
            None, None, Some(hinst), None,
        ) else {
            return;
        };

        init_controls(hwnd, hinst, dpi, uninstall_mode);
        let _ = ShowWindow(hwnd, SW_SHOW);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn make_ctrl(
    parent: HWND,
    hinst: HINSTANCE,
    cls: &str,
    text: &str,
    style: WINDOW_STYLE,
    ex: WINDOW_EX_STYLE,
    rect: (i32, i32, i32, i32),
    id: usize,
    font: HFONT,
) -> HWND {
    let cls_w = to_wide(cls);
    let txt_w = to_wide(text);
    let h = unsafe {
        CreateWindowExW(
            ex,
            PCWSTR(cls_w.as_ptr()),
            PCWSTR(txt_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | style,
            rect.0, rect.1, rect.2, rect.3,
            Some(parent),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(id as *mut _)),
            Some(hinst),
            None,
        )
    }
    .unwrap_or_default();
    if !font.is_invalid() {
        unsafe { SendMessageW(h, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1))) };
    }
    h
}

unsafe fn init_controls(hwnd: HWND, hinst: HINSTANCE, dpi: i32, uninstall_mode: bool) {
    let font_ui = create_font(15, 400, dpi);
    let font_title = create_font(22, 700, dpi);
    let font_sub = create_font(13, 400, dpi);
    let sc = |v: i32| s(v, dpi);
    let left = sc(24);
    let full_w = sc(496);

    let (mut path_edit, mut browse_btn) = (HWND::default(), HWND::default());
    let (mut chk_service, mut chk_startmenu, mut chk_desktop, mut chk_launch) =
        (HWND::default(), HWND::default(), HWND::default(), HWND::default());

    let progress_y = if uninstall_mode {
        unsafe {
            make_ctrl(
                hwnd, hinst, "STATIC",
                "将移除 QuickUp 程序文件、桌面/开始菜单快捷方式并停止卸载 QuickUpIndexService 系统服务。\n用户配置与日志保留在 %APPDATA%\\nookloom\\quickup 中。",
                WINDOW_STYLE(0), WINDOW_EX_STYLE(0),
                (left, sc(102), full_w, sc(46)), 0, font_ui,
            );
        }
        sc(166)
    } else {
        let def_dir = default_install_dir().display().to_string();
        unsafe {
            make_ctrl(hwnd, hinst, "STATIC", "安装目标文件夹：", WINDOW_STYLE(0), WINDOW_EX_STYLE(0), (left, sc(98), sc(180), sc(20)), 0, font_ui);
            path_edit = make_ctrl(hwnd, hinst, "EDIT", &def_dir, WS_TABSTOP | WS_BORDER | WINDOW_STYLE(0x0080), WINDOW_EX_STYLE(0), (left, sc(122), sc(402), sc(28)), ID_PATH_EDIT, font_ui);
            browse_btn = make_ctrl(hwnd, hinst, "BUTTON", "浏览...", WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32), WINDOW_EX_STYLE(0), (left + sc(410), sc(121), sc(86), sc(30)), ID_BROWSE_BTN, font_ui);

            let chk_style = WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32);
            chk_service = make_ctrl(hwnd, hinst, "BUTTON", "注册并启动 NTFS 实时索引系统服务（推荐，主程序常驻 ~20MB）", chk_style, WINDOW_EX_STYLE(0), (left, sc(162), full_w, sc(24)), ID_CHK_SERVICE, font_ui);
            chk_startmenu = make_ctrl(hwnd, hinst, "BUTTON", "创建开始菜单快捷方式", chk_style, WINDOW_EX_STYLE(0), (left, sc(190), sc(220), sc(24)), ID_CHK_STARTMENU, font_ui);
            chk_desktop = make_ctrl(hwnd, hinst, "BUTTON", "创建桌面快捷方式", chk_style, WINDOW_EX_STYLE(0), (left + sc(240), sc(190), sc(220), sc(24)), ID_CHK_DESKTOP, font_ui);
            chk_launch = make_ctrl(hwnd, hinst, "BUTTON", "安装完成后以普通用户权限立即启动 QuickUp", chk_style, WINDOW_EX_STYLE(0), (left, sc(218), full_w, sc(24)), ID_CHK_LAUNCH, font_ui);

            for chk in [chk_service, chk_startmenu, chk_desktop, chk_launch] {
                SendMessageW(chk, BM_SETCHECK, Some(WPARAM(1)), Some(LPARAM(0)));
            }
        }
        sc(260)
    };

    let status_init = if uninstall_mode {
        "准备就绪，点击“确认卸载”移除程序与系统服务"
    } else {
        "准备就绪，点击“立即安装”开始部署"
    };
    let (progress_bar, status_label, action_btn, cancel_btn) = unsafe {
        let st = make_ctrl(hwnd, hinst, "STATIC", status_init, WINDOW_STYLE(0), WINDOW_EX_STYLE(0), (left, progress_y, full_w, sc(20)), 0, font_ui);
        let pb_cls = String::from_utf16_lossy(PROGRESS_CLASSW.as_wide());
        let pb = make_ctrl(hwnd, hinst, &pb_cls, "", WINDOW_STYLE(0), WINDOW_EX_STYLE(0), (left, progress_y + sc(26), full_w, sc(18)), 0, HFONT::default());
        SendMessageW(pb, PBM_SETRANGE32, Some(WPARAM(0)), Some(LPARAM(100)));

        let btn_y = progress_y + sc(62);
        let act_txt = if uninstall_mode { "确认卸载" } else { "立即安装" };
        let act = make_ctrl(hwnd, hinst, "BUTTON", act_txt, WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32), WINDOW_EX_STYLE(0), (left + full_w - sc(206), btn_y, sc(102), sc(34)), ID_ACTION_BTN, font_ui);
        let cancel = make_ctrl(hwnd, hinst, "BUTTON", "取消", WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32), WINDOW_EX_STYLE(0), (left + full_w - sc(94), btn_y, sc(94), sc(34)), ID_CANCEL_BTN, font_ui);
        (pb, st, act, cancel)
    };

    let _ = UI.set(Mutex::new(UiState {
        uninstall_mode,
        busy: false,
        finished: false,
        dpi,
        hwnd,
        path_edit,
        browse_btn,
        chk_service,
        chk_startmenu,
        chk_desktop,
        chk_launch,
        progress_bar,
        status_label,
        action_btn,
        cancel_btn,
        font_ui,
        font_title,
        font_sub,
        pending_status: String::new(),
        done_result: None,
    }));
}

unsafe fn read_edit_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n]).trim().to_string()
}

unsafe fn is_checked(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 == 1 }
}

unsafe fn set_ctrl_enabled(hwnd: HWND, enabled: bool) {
    if !hwnd.0.is_null() {
        let _ = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(hwnd, enabled) };
    }
}

unsafe fn paint_banner(hwnd: HWND, state: &UiState) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let sc = |v: i32| s(v, state.dpi);

    // 顶部品牌蓝色横幅 (#2563EB -> COLORREF BGR = 0x00EB6325)
    let banner = RECT { left: 0, top: 0, right: sc(600), bottom: sc(80) };
    let brush = unsafe { CreateSolidBrush(COLORREF(0x00EB_6325)) };
    unsafe {
        FillRect(hdc, &banner, brush);
        let _ = DeleteObject(brush.into());
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(0x00FF_FFFF));

        let old = SelectObject(hdc, state.font_title.into());
        let title_str = if state.uninstall_mode {
            format!("卸载 QuickUp v{APP_VERSION}")
        } else {
            format!("QuickUp v{APP_VERSION}")
        };
        let mut title = to_wide(&title_str);
        let title_len = title.len().saturating_sub(1);
        let mut r1 = RECT { left: sc(24), top: sc(14), right: sc(520), bottom: sc(46) };
        DrawTextW(hdc, &mut title[..title_len], &mut r1, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

        SelectObject(hdc, state.font_sub.into());
        SetTextColor(hdc, COLORREF(0x00FE_E8DB));
        let mut sub = to_wide("Nookloom 桌面快速启动器 · 原生中文拼音检索 & NTFS 实时索引");
        let sub_len = sub.len().saturating_sub(1);
        let mut r2 = RECT { left: sc(24), top: sc(46), right: sc(520), bottom: sc(68) };
        DrawTextW(hdc, &mut sub[..sub_len], &mut r2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

        SelectObject(hdc, old);
        let _ = EndPaint(hwnd, &ps);
    }
}

fn start_background_worker() {
    let (uninstall_mode, hwnd_raw, opts) = {
        let mut st = UI.get().unwrap().lock().unwrap();
        if st.busy || st.finished {
            return;
        }
        let dir_text = unsafe { read_edit_text(st.path_edit) };
        let install_dir = if dir_text.is_empty() {
            default_install_dir()
        } else {
            PathBuf::from(dir_text)
        };
        let opts = InstallOptions {
            install_dir,
            install_service: unsafe { is_checked(st.chk_service) },
            create_start_menu: unsafe { is_checked(st.chk_startmenu) },
            create_desktop: unsafe { is_checked(st.chk_desktop) },
            launch_after: unsafe { is_checked(st.chk_launch) },
        };
        st.busy = true;
        unsafe {
            for h in [st.path_edit, st.browse_btn, st.chk_service, st.chk_startmenu, st.chk_desktop, st.chk_launch, st.action_btn, st.cancel_btn] {
                set_ctrl_enabled(h, false);
            }
        }
        (st.uninstall_mode, st.hwnd.0 as isize, opts)
    };

    thread::spawn(move || {
        let post_progress = move |pct: u32, msg: &str| {
            if let Some(m) = UI.get()
                && let Ok(mut st) = m.lock()
            {
                st.pending_status = msg.to_string();
            }
            let hwnd = HWND(hwnd_raw as *mut _);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_PROGRESS, WPARAM(pct as usize), LPARAM(0));
            }
        };

        let result = if uninstall_mode {
            ops::run_uninstall(post_progress)
        } else {
            ops::run_install(&opts, post_progress)
        };

        if let Some(m) = UI.get()
            && let Ok(mut st) = m.lock()
        {
            st.done_result = Some(result);
        }
        let hwnd = HWND(hwnd_raw as *mut _);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_DONE, WPARAM(0), LPARAM(0));
        }
    });
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            if let Some(m) = UI.get()
                && let Ok(st) = m.lock()
            {
                unsafe { paint_banner(hwnd, &st) };
                return LRESULT(0);
            }
        }
        WM_CTLCOLORSTATIC => {
            // 让静态文本标签使用透明白底，避免在白色窗口上出现灰色方框背景
            let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
            unsafe {
                SetBkMode(hdc, TRANSPARENT);
                let brush: HBRUSH = GetSysColorBrush(windows::Win32::Graphics::Gdi::COLOR_WINDOW);
                return LRESULT(brush.0 as isize);
            }
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            match id {
                ID_BROWSE_BTN => {
                    if let Some(folder) = pick_install_folder(hwnd) {
                        let text = to_wide(&folder.display().to_string());
                        if let Some(m) = UI.get()
                            && let Ok(st) = m.lock()
                        {
                            unsafe { let _ = SetWindowTextW(st.path_edit, PCWSTR(text.as_ptr())); }
                        }
                    }
                    return LRESULT(0);
                }
                ID_ACTION_BTN => {
                    start_background_worker();
                    return LRESULT(0);
                }
                ID_CANCEL_BTN => {
                    let can_close = UI.get().and_then(|m| m.lock().ok()).is_none_or(|st| !st.busy);
                    if can_close {
                        unsafe { let _ = DestroyWindow(hwnd); }
                    }
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        WM_APP_PROGRESS => {
            if let Some(m) = UI.get()
                && let Ok(st) = m.lock()
            {
                let txt = to_wide(&st.pending_status);
                unsafe {
                    SendMessageW(st.progress_bar, PBM_SETPOS, Some(wparam), Some(LPARAM(0)));
                    let _ = SetWindowTextW(st.status_label, PCWSTR(txt.as_ptr()));
                }
            }
            return LRESULT(0);
        }
        WM_APP_DONE => {
            let outcome = if let Some(m) = UI.get()
                && let Ok(mut st) = m.lock()
            {
                st.busy = false;
                let res = st.done_result.take().unwrap_or(Ok(()));
                if res.is_ok() {
                    st.finished = true;
                    let done_lbl = to_wide("完成");
                    unsafe {
                        let _ = SetWindowTextW(st.cancel_btn, PCWSTR(done_lbl.as_ptr()));
                        set_ctrl_enabled(st.cancel_btn, true);
                    }
                } else {
                    unsafe {
                        for h in [st.path_edit, st.browse_btn, st.chk_service, st.chk_startmenu, st.chk_desktop, st.chk_launch, st.action_btn, st.cancel_btn] {
                            set_ctrl_enabled(h, true);
                        }
                    }
                }
                Some((st.uninstall_mode, res))
            } else {
                None
            };
            if let Some((uninstall_mode, res)) = outcome {
                match res {
                    Ok(()) => {
                        let msg = to_wide(if uninstall_mode {
                            "QuickUp 与索引服务已卸载完成。"
                        } else {
                            "QuickUp v1.0.1 安装成功！\n已部署至目标目录并完成配置。"
                        });
                        let cap = to_wide("QuickUp 安装向导");
                        unsafe { MessageBoxW(Some(hwnd), PCWSTR(msg.as_ptr()), PCWSTR(cap.as_ptr()), MB_OK | MB_ICONINFORMATION) };
                    }
                    Err(err) => {
                        let msg = to_wide(&format!("操作失败：{err}"));
                        let cap = to_wide("QuickUp 安装向导");
                        unsafe { MessageBoxW(Some(hwnd), PCWSTR(msg.as_ptr()), PCWSTR(cap.as_ptr()), MB_OK | MB_ICONERROR) };
                    }
                }
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            let busy = UI.get().and_then(|m| m.lock().ok()).is_some_and(|st| st.busy);
            if busy {
                return LRESULT(0);
            }
        }
        WM_DESTROY => {
            if let Some(m) = UI.get()
                && let Ok(st) = m.lock()
            {
                unsafe {
                    for f in [st.font_ui, st.font_title, st.font_sub] {
                        if !f.is_invalid() {
                            let _ = DeleteObject(f.into());
                        }
                    }
                }
            }
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
