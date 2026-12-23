//! Native Win32 LLM provider setup dialog. No WebView or extra GUI crates.

#![cfg(windows)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use saiva_brain::{
    key_for_connection_test, load_setup_state, preset_by_id, save_llm_setup,
    test_provider_connection_blocking, wipe_secret, ConnectionTestRequest, KeySaveAction,
    LlmSetupDraft, PROVIDER_PRESETS,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, GetStockObject, UpdateWindow, DEFAULT_CHARSET, DEFAULT_GUI_FONT, FW_NORMAL,
    HBRUSH, HFONT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetDlgItem, GetMessageW,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, IsDialogMessageW, IsWindow,
    LoadCursorW, MessageBoxW, MoveWindow, PostMessageW, PostQuitMessage, RegisterClassW,
    SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    TranslateMessage, BN_CLICKED, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CBN_SELCHANGE,
    CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CS_HREDRAW, CS_VREDRAW,
    CW_USEDEFAULT, ES_AUTOHSCROLL, ES_PASSWORD, GWLP_USERDATA, HMENU, IDC_ARROW, MB_ICONERROR,
    MB_ICONINFORMATION, MB_OK, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SW_SHOW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY,
    WM_DPICHANGED, WM_SETFONT, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_MINIMIZEBOX,
    WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const CLASS_NAME: PCWSTR = w!("SaiVaLlmSetup");
const WM_TEST_DONE: u32 = WM_APP + 40;

const IDC_PROVIDER: i32 = 1001;
const IDC_MODEL: i32 = 1002;
const IDC_BASEURL: i32 = 1003;
const IDC_KEY: i32 = 1004;
const IDC_SHOW: i32 = 1005;
const IDC_TEST: i32 = 1006;
const IDC_SAVE: i32 = 1007;
const IDC_CANCEL: i32 = 1008;
const IDC_CLEAR: i32 = 1009;
const IDC_STATUS: i32 = 1010;
const IDC_PROVIDER_LBL: i32 = 1011;
const IDC_MODEL_LBL: i32 = 1012;
const IDC_BASE_LBL: i32 = 1013;
const IDC_KEY_LBL: i32 = 1014;
const IDC_HINT: i32 = 1015;
const IDC_INSTR_LBL: i32 = 1016;
const IDC_INSTR: i32 = 1017;

const EM_SETPASSWORDCHAR: u32 = 0x00CC;
const BM_GETCHECK: u32 = 0x00F0;

static DIALOG_OPEN: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupDialogResult {
    Saved,
    Cancelled,
}

struct DialogState {
    hwnd: HWND,
    dpi: u32,
    testing: bool,
    has_saved_key: bool,
    test_result: Arc<Mutex<Option<Result<String, String>>>>,
}

thread_local! {
    static SAVED_FLAG: std::cell::RefCell<Option<Arc<AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

/// Show the modal setup dialog. Returns whether the user saved.
pub fn show_setup_dialog() -> Result<SetupDialogResult, String> {
    if DIALOG_OPEN.swap(true, Ordering::SeqCst) {
        return Ok(SetupDialogResult::Cancelled);
    }
    let result = unsafe { run_dialog() };
    DIALOG_OPEN.store(false, Ordering::SeqCst);
    result
}

unsafe fn run_dialog() -> Result<SetupDialogResult, String> {
    crate::dpi::enable_thread_dpi();
    unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: HINSTANCE(instance.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(std::ptr::null_mut()),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassW(&class);

        let saved = Arc::new(AtomicBool::new(false));
        let state = Box::new(DialogState {
            hwnd: HWND::default(),
            dpi: 96,
            testing: false,
            has_saved_key: false,
            test_result: Arc::new(Mutex::new(None)),
        });
        let state_ptr = Box::into_raw(state);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS_NAME,
            w!("Configure LLM Provider"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            560,
            540,
            None,
            None,
            Some(HINSTANCE(instance.0)),
            Some(state_ptr as *const _),
        )
        .map_err(|e| {
            drop(Box::from_raw(state_ptr));
            e.to_string()
        })?;

        (*state_ptr).hwnd = hwnd;
        SAVED_FLAG.with(|slot| *slot.borrow_mut() = Some(saved.clone()));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if !windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if !IsWindow(Some(hwnd)).as_bool() {
                break;
            }
        }

        Ok(if saved.load(Ordering::SeqCst) {
            SetupDialogResult::Saved
        } else {
            SetupDialogResult::Cancelled
        })
    }
}

unsafe fn state_mut<'a>(hwnd: HWND) -> Option<&'a mut DialogState> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
        ptr.as_mut()
    }
}

fn scale(v: i32, dpi: u32) -> i32 {
    ((v as i64 * dpi as i64) / 96) as i32
}

fn child_menu(id: i32) -> HMENU {
    HMENU(id as isize as *mut _)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => {
                let create =
                    lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
                if !create.is_null() {
                    let ptr = (*create).lpCreateParams as *mut DialogState;
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
                    if let Some(state) = ptr.as_mut() {
                        state.hwnd = hwnd;
                        state.dpi = GetDpiForWindow(hwnd).max(96);
                    }
                }
                create_controls(hwnd);
                populate_from_state(hwnd);
                layout(hwnd);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                if let Some(state) = state_mut(hwnd) {
                    state.dpi = ((wparam.0 as u32) & 0xffff).max(96);
                }
                let rect = lparam.0 as *const RECT;
                if !rect.is_null() {
                    let r = *rect;
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                layout(hwnd);
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = (wparam.0 as u32 & 0xffff) as i32;
                let code = ((wparam.0 as u32 >> 16) & 0xffff) as u16;
                match id {
                    IDC_PROVIDER if code == CBN_SELCHANGE as u16 => {
                        on_provider_changed(hwnd);
                        LRESULT(0)
                    }
                    IDC_SHOW if code == BN_CLICKED as u16 => {
                        toggle_show_key(hwnd);
                        LRESULT(0)
                    }
                    IDC_TEST if code == BN_CLICKED as u16 => {
                        start_test(hwnd);
                        LRESULT(0)
                    }
                    IDC_SAVE if code == BN_CLICKED as u16 => {
                        on_save(hwnd);
                        LRESULT(0)
                    }
                    IDC_CLEAR if code == BN_CLICKED as u16 => {
                        on_clear_key(hwnd);
                        LRESULT(0)
                    }
                    IDC_CANCEL if code == BN_CLICKED as u16 => {
                        let _ = DestroyWindow(hwnd);
                        LRESULT(0)
                    }
                    _ => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            WM_TEST_DONE => {
                finish_test(hwnd);
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                if let Some(state) = state_mut(hwnd) {
                    let ptr = state as *mut DialogState;
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(ptr));
                }
                SAVED_FLAG.with(|slot| *slot.borrow_mut() = None);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe fn create_controls(hwnd: HWND) {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let hinst = HINSTANCE(instance.0);
        let child = WS_CHILD | WS_VISIBLE;
        let edit = child | WS_TABSTOP;
        let _ = create_child(
            hwnd,
            hinst,
            w!("STATIC"),
            w!("Provider"),
            child,
            IDC_PROVIDER_LBL,
        );
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("COMBOBOX"),
            w!(""),
            child | WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(0x0003),
            0,
            0,
            10,
            10,
            Some(hwnd),
            Some(child_menu(IDC_PROVIDER)),
            Some(hinst),
            None,
        );
        let _ = create_child(hwnd, hinst, w!("STATIC"), w!("Model"), child, IDC_MODEL_LBL);
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("COMBOBOX"),
            w!(""),
            child | WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(0x0002),
            0,
            0,
            10,
            10,
            Some(hwnd),
            Some(child_menu(IDC_MODEL)),
            Some(hinst),
            None,
        );
        let _ = create_child(
            hwnd,
            hinst,
            w!("STATIC"),
            w!("Base URL (optional except Custom)"),
            child,
            IDC_BASE_LBL,
        );
        let _ = create_child_ex(
            hwnd,
            hinst,
            w!("EDIT"),
            w!(""),
            edit | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            WS_EX_CLIENTEDGE,
            IDC_BASEURL,
        );
        let _ = create_child(hwnd, hinst, w!("STATIC"), w!("API key"), child, IDC_KEY_LBL);
        let _ = create_child_ex(
            hwnd,
            hinst,
            w!("EDIT"),
            w!(""),
            edit | WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WINDOW_STYLE(ES_PASSWORD as u32),
            WS_EX_CLIENTEDGE,
            IDC_KEY,
        );
        let _ = create_child(
            hwnd,
            hinst,
            w!("BUTTON"),
            w!("Show key"),
            child | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            IDC_SHOW,
        );
        let _ = create_child(
            hwnd,
            hinst,
            w!("STATIC"),
            w!("Leave the key blank to keep a saved key. Keys are stored in Windows Credential Manager."),
            child,
            IDC_HINT,
        );
        let _ = create_child(
            hwnd,
            hinst,
            w!("STATIC"),
            w!("Custom instructions (cannot override safety / Confirm / privacy)"),
            child,
            IDC_INSTR_LBL,
        );
        let _ = create_child_ex(
            hwnd,
            hinst,
            w!("EDIT"),
            w!(""),
            edit | WS_VSCROLL | WINDOW_STYLE(0x0004),
            WS_EX_CLIENTEDGE,
            IDC_INSTR,
        );
        let _ = create_child(hwnd, hinst, w!("STATIC"), w!(""), child, IDC_STATUS);
        let _ = create_child(
            hwnd,
            hinst,
            w!("BUTTON"),
            w!("Test Connection"),
            child | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            IDC_TEST,
        );
        let _ = create_child(
            hwnd,
            hinst,
            w!("BUTTON"),
            w!("Clear saved key"),
            child | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            IDC_CLEAR,
        );
        let _ = create_child(
            hwnd,
            hinst,
            w!("BUTTON"),
            w!("Save"),
            child | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            IDC_SAVE,
        );
        let _ = create_child(
            hwnd,
            hinst,
            w!("BUTTON"),
            w!("Cancel"),
            child | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            IDC_CANCEL,
        );
    }
}

unsafe fn create_child(
    parent: HWND,
    hinst: HINSTANCE,
    class: PCWSTR,
    title: PCWSTR,
    style: WINDOW_STYLE,
    id: i32,
) -> windows::core::Result<HWND> {
    unsafe {
        create_child_ex(
            parent,
            hinst,
            class,
            title,
            style,
            WINDOW_EX_STYLE::default(),
            id,
        )
    }
}

unsafe fn create_child_ex(
    parent: HWND,
    hinst: HINSTANCE,
    class: PCWSTR,
    title: PCWSTR,
    style: WINDOW_STYLE,
    ex: WINDOW_EX_STYLE,
    id: i32,
) -> windows::core::Result<HWND> {
    unsafe {
        CreateWindowExW(
            ex,
            class,
            title,
            style,
            0,
            0,
            10,
            10,
            Some(parent),
            Some(child_menu(id)),
            Some(hinst),
            None,
        )
    }
}

unsafe fn populate_from_state(hwnd: HWND) {
    unsafe {
        let setup = load_setup_state();
        if let Some(state) = state_mut(hwnd) {
            state.has_saved_key = setup.has_saved_key;
        }
        let provider = GetDlgItem(Some(hwnd), IDC_PROVIDER).unwrap_or_default();
        SendMessageW(provider, CB_RESETCONTENT, Some(WPARAM(0)), Some(LPARAM(0)));
        let mut selected = 0i32;
        for (i, preset) in PROVIDER_PRESETS.iter().enumerate() {
            let wide = wide(preset.label);
            SendMessageW(
                provider,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
            if preset.id == setup.provider {
                selected = i as i32;
            }
        }
        SendMessageW(
            provider,
            CB_SETCURSEL,
            Some(WPARAM(selected as usize)),
            Some(LPARAM(0)),
        );
        fill_models(hwnd, &setup.provider, &setup.model);
        set_text(hwnd, IDC_BASEURL, &setup.base_url);
        set_text(hwnd, IDC_KEY, "");
        set_text(
            hwnd,
            IDC_INSTR,
            &saiva_brain::load_disk_config().custom_instructions,
        );
        let hint = if setup.has_saved_key {
            "A saved API key is already stored. Leave the field blank to keep it, type a new key to replace it, or clear it."
        } else if setup.has_env_key {
            "An environment API key is set. You can still save a Credential Manager key for this provider."
        } else {
            "Paste your API key. It is stored in Windows Credential Manager, never in config.toml."
        };
        set_text(hwnd, IDC_HINT, hint);
        set_text(hwnd, IDC_STATUS, "Ready.");
    }
}

unsafe fn fill_models(hwnd: HWND, provider: &str, current: &str) {
    unsafe {
        let model = GetDlgItem(Some(hwnd), IDC_MODEL).unwrap_or_default();
        SendMessageW(model, CB_RESETCONTENT, Some(WPARAM(0)), Some(LPARAM(0)));
        for item in model_choices(provider) {
            let wide = wide(item);
            SendMessageW(
                model,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
        set_text(hwnd, IDC_MODEL, current);
    }
}

fn model_choices(provider: &str) -> Vec<&'static str> {
    match provider {
        "openai" => vec!["gpt-6-luna", "gpt-4o", "gpt-4.1-mini", "gpt-4.1", "gpt-5.4"],
        "openrouter" => vec![
            "openai/gpt-6-luna",
            "openai/gpt-4o",
            "anthropic/claude-3.5-sonnet",
        ],
        "groq" => vec!["openai/gpt-oss-120b", "qwen/qwen3.6-27b"],
        "deepseek" => vec!["deepseek-flash", "deepseek-reasoner"],
        "gemini" => vec![
            "gemini-3.8-flash",
            "gemini-3.5-flash-lite",
            "gemini-helium",
            "gemini-4-neon",
        ],
        _ => vec!["gpt-6-luna"],
    }
}

unsafe fn on_provider_changed(hwnd: HWND) {
    unsafe {
        let id = selected_provider_id(hwnd);
        if let Some(preset) = preset_by_id(&id) {
            fill_models(hwnd, preset.id, preset.default_model);
            set_text(hwnd, IDC_BASEURL, preset.default_base_url);
            let setup_saved =
                saiva_brain::read_os_credential(&saiva_brain::credential_name_for(&id)).is_some();
            if let Some(state) = state_mut(hwnd) {
                state.has_saved_key = setup_saved;
            }
            set_text(hwnd, IDC_KEY, "");
            let hint = if setup_saved {
                "A saved API key is already stored. Leave the field blank to keep it, type a new key to replace it, or clear it."
            } else {
                "Paste your API key. It is stored in Windows Credential Manager, never in config.toml."
            };
            set_text(hwnd, IDC_HINT, hint);
            set_text(hwnd, IDC_STATUS, "Ready.");
        }
    }
}

unsafe fn selected_provider_id(hwnd: HWND) -> String {
    unsafe {
        let provider = GetDlgItem(Some(hwnd), IDC_PROVIDER).unwrap_or_default();
        let idx = SendMessageW(provider, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 as i32;
        PROVIDER_PRESETS
            .get(idx.max(0) as usize)
            .map(|p| p.id.to_string())
            .unwrap_or_else(|| "openai".into())
    }
}

unsafe fn toggle_show_key(hwnd: HWND) {
    unsafe {
        let show = is_checked(hwnd, IDC_SHOW);
        let key = GetDlgItem(Some(hwnd), IDC_KEY).unwrap_or_default();
        let ch = if show { 0usize } else { '*' as usize };
        SendMessageW(key, EM_SETPASSWORDCHAR, Some(WPARAM(ch)), Some(LPARAM(0)));
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(key), None, true);
    }
}

unsafe fn is_checked(hwnd: HWND, id: i32) -> bool {
    unsafe {
        let ctrl = GetDlgItem(Some(hwnd), id).unwrap_or_default();
        SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 == 1
    }
}

unsafe fn start_test(hwnd: HWND) {
    unsafe {
        if state_mut(hwnd).is_some_and(|s| s.testing) {
            return;
        }
        let provider = selected_provider_id(hwnd);
        let model = get_text(hwnd, IDC_MODEL);
        let base_url = get_text(hwnd, IDC_BASEURL);
        let mut typed = get_text(hwnd, IDC_KEY);
        let api_key = if typed.trim().is_empty() {
            key_for_connection_test(&provider, "")
        } else {
            typed.trim().to_string()
        };
        wipe_secret(&mut typed);
        if let Some(state) = state_mut(hwnd) {
            state.testing = true;
        }
        set_text(hwnd, IDC_STATUS, "Testing connection…");
        enable(hwnd, IDC_TEST, false);
        let slot = state_mut(hwnd)
            .map(|s| s.test_result.clone())
            .unwrap_or_else(|| Arc::new(Mutex::new(None)));
        let hwnd_bits = hwnd.0 as isize;
        std::thread::spawn(move || {
            let mut req = ConnectionTestRequest {
                provider,
                model,
                base_url,
                api_key,
            };
            let result = test_provider_connection_blocking(&req);
            wipe_secret(&mut req.api_key);
            *slot.lock().unwrap() = Some(result);
            let hwnd = HWND(hwnd_bits as *mut _);
            let _ = PostMessageW(Some(hwnd), WM_TEST_DONE, WPARAM(0), LPARAM(0));
        });
    }
}

unsafe fn finish_test(hwnd: HWND) {
    unsafe {
        let result = state_mut(hwnd).and_then(|s| s.test_result.lock().unwrap().take());
        if let Some(state) = state_mut(hwnd) {
            state.testing = false;
        }
        enable(hwnd, IDC_TEST, true);
        match result {
            Some(Ok(msg)) => set_text(hwnd, IDC_STATUS, &msg),
            Some(Err(err)) => set_text(hwnd, IDC_STATUS, &err),
            None => set_text(hwnd, IDC_STATUS, "Connection test finished."),
        }
    }
}

unsafe fn on_save(hwnd: HWND) {
    unsafe {
        let provider = selected_provider_id(hwnd);
        let model = get_text(hwnd, IDC_MODEL);
        let base_url = get_text(hwnd, IDC_BASEURL);
        let mut typed = get_text(hwnd, IDC_KEY);
        let has_saved = state_mut(hwnd).map(|s| s.has_saved_key).unwrap_or(false);
        let key_action = if !typed.trim().is_empty() {
            KeySaveAction::Replace
        } else {
            KeySaveAction::Keep
        };
        if key_action == KeySaveAction::Keep && !has_saved {
            let env_ok = preset_by_id(&provider)
                .and_then(|p| {
                    std::env::var(p.key_env)
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                })
                .is_some();
            if !env_ok {
                wipe_secret(&mut typed);
                set_text(
                    hwnd,
                    IDC_STATUS,
                    "Enter an API key, or set the provider environment variable.",
                );
                return;
            }
        }
        let mut draft = LlmSetupDraft {
            provider,
            model,
            base_url,
            api_key: typed.trim().to_string(),
            key_action,
            custom_instructions: get_text(hwnd, IDC_INSTR),
        };
        wipe_secret(&mut typed);
        match save_llm_setup(&draft) {
            Ok(()) => {
                wipe_secret(&mut draft.api_key);
                SAVED_FLAG.with(|slot| {
                    if let Some(flag) = slot.borrow().as_ref() {
                        flag.store(true, Ordering::SeqCst);
                    }
                });
                let _ = MessageBoxW(
                    Some(hwnd),
                    w!("Saved. The daemon reloads the provider automatically; restart if a turn is already in flight."),
                    w!("SaiVa"),
                    MB_OK | MB_ICONINFORMATION,
                );
                let _ = DestroyWindow(hwnd);
            }
            Err(err) => {
                wipe_secret(&mut draft.api_key);
                set_text(hwnd, IDC_STATUS, &err.to_string());
                let wide = wide(&err.to_string());
                let _ = MessageBoxW(
                    Some(hwnd),
                    PCWSTR(wide.as_ptr()),
                    w!("SaiVa"),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
    }
}

unsafe fn on_clear_key(hwnd: HWND) {
    unsafe {
        let provider = selected_provider_id(hwnd);
        let name = saiva_brain::credential_name_for(&provider);
        let _ = saiva_brain::delete_os_credential(&name);
        if let Some(state) = state_mut(hwnd) {
            state.has_saved_key = false;
        }
        set_text(hwnd, IDC_KEY, "");
        set_text(
            hwnd,
            IDC_STATUS,
            "Saved API key removed from Windows Credential Manager.",
        );
        set_text(
            hwnd,
            IDC_HINT,
            "Paste your API key. It is stored in Windows Credential Manager, never in config.toml.",
        );
    }
}

unsafe fn layout(hwnd: HWND) {
    unsafe {
        let dpi = state_mut(hwnd).map(|s| s.dpi).unwrap_or(96);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            scale(560, dpi),
            scale(540, dpi),
            SWP_NOMOVE | SWP_NOZORDER,
        );
        place(hwnd, IDC_PROVIDER_LBL, 20, 18, 120, 20, dpi);
        place(hwnd, IDC_PROVIDER, 150, 16, 370, 200, dpi);
        place(hwnd, IDC_MODEL_LBL, 20, 56, 120, 20, dpi);
        place(hwnd, IDC_MODEL, 150, 54, 370, 200, dpi);
        place(hwnd, IDC_BASE_LBL, 20, 94, 500, 20, dpi);
        place(hwnd, IDC_BASEURL, 20, 116, 500, 26, dpi);
        place(hwnd, IDC_KEY_LBL, 20, 154, 120, 20, dpi);
        place(hwnd, IDC_KEY, 20, 176, 390, 26, dpi);
        place(hwnd, IDC_SHOW, 420, 178, 100, 22, dpi);
        place(hwnd, IDC_HINT, 20, 212, 500, 36, dpi);
        place(hwnd, IDC_INSTR_LBL, 20, 250, 500, 20, dpi);
        place(hwnd, IDC_INSTR, 20, 272, 500, 72, dpi);
        place(hwnd, IDC_STATUS, 20, 352, 500, 36, dpi);
        place(hwnd, IDC_TEST, 20, 400, 140, 30, dpi);
        place(hwnd, IDC_CLEAR, 170, 400, 140, 30, dpi);
        place(hwnd, IDC_SAVE, 320, 400, 90, 30, dpi);
        place(hwnd, IDC_CANCEL, 420, 400, 100, 30, dpi);
        apply_font(hwnd, dpi);
    }
}

unsafe fn place(hwnd: HWND, id: i32, x: i32, y: i32, w: i32, h: i32, dpi: u32) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(hwnd), id) {
            let _ = MoveWindow(
                ctrl,
                scale(x, dpi),
                scale(y, dpi),
                scale(w, dpi),
                scale(h, dpi),
                true,
            );
        }
    }
}

unsafe fn apply_font(hwnd: HWND, dpi: u32) {
    unsafe {
        let height = -scale(14, dpi);
        let font = CreateFontW(
            height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
            w!("Segoe UI"),
        );
        let font = if font.is_invalid() {
            HFONT(GetStockObject(DEFAULT_GUI_FONT).0)
        } else {
            font
        };
        for id in [
            IDC_PROVIDER,
            IDC_MODEL,
            IDC_BASEURL,
            IDC_KEY,
            IDC_SHOW,
            IDC_TEST,
            IDC_SAVE,
            IDC_CANCEL,
            IDC_CLEAR,
            IDC_STATUS,
            IDC_HINT,
            IDC_PROVIDER_LBL,
            IDC_MODEL_LBL,
            IDC_BASE_LBL,
            IDC_KEY_LBL,
            IDC_INSTR_LBL,
            IDC_INSTR,
        ] {
            if let Ok(ctrl) = GetDlgItem(Some(hwnd), id) {
                SendMessageW(
                    ctrl,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
        }
    }
}

unsafe fn set_text(hwnd: HWND, id: i32, text: &str) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(hwnd), id) {
            let wide = wide(text);
            let _ = SetWindowTextW(ctrl, PCWSTR(wide.as_ptr()));
        }
    }
}

unsafe fn get_text(hwnd: HWND, id: i32) -> String {
    unsafe {
        let Ok(ctrl) = GetDlgItem(Some(hwnd), id) else {
            return String::new();
        };
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let n = GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

unsafe fn enable(hwnd: HWND, id: i32, on: bool) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(hwnd), id) {
            let _ = EnableWindow(ctrl, on);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
