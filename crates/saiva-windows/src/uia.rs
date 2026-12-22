#![cfg(windows)]

use std::time::{Duration, Instant};

use saiva_core::{
    index_visible_nodes, require_actionable_node, AccessibilityNode, AccessibilityTree, CoreError,
    UiaPattern,
};
use windows::core::BSTR;
use windows::core::PWSTR;
use windows::core::BOOL;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, TreeScope_Element, UIA_BoundingRectanglePropertyId,
    UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId,
    UIA_ControlTypePropertyId, UIA_CustomControlTypeId, UIA_DataItemControlTypeId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_ExpandCollapsePatternId,
    UIA_GroupControlTypeId, UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId,
    UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId, UIA_ListControlTypeId, UIA_ListItemControlTypeId,
    UIA_MenuBarControlTypeId, UIA_MenuControlTypeId, UIA_MenuItemControlTypeId,
    UIA_NamePropertyId, UIA_PaneControlTypeId, UIA_RadioButtonControlTypeId,
    UIA_SelectionItemPatternId, UIA_SplitButtonControlTypeId, UIA_TabControlTypeId,
    UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TogglePatternId,
    UIA_ToolBarControlTypeId, UIA_TreeControlTypeId, UIA_TreeItemControlTypeId,
    UIA_ValuePatternId, UIA_WindowControlTypeId, UIA_CONTROLTYPE_ID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible,
};

/// Bounds for the accessibility walk so heavy WebView2/Electron apps (Teams,
/// Outlook, Edge) reach deep interactive controls (filter pills, tabs, chat
/// items) without stalling observation.
const MAX_UIA_DEPTH: usize = 32;
const MAX_UIA_NODES: usize = 350;
const MAX_UIA_VISITED: usize = 5000;
const UIA_BUDGET: Duration = Duration::from_millis(600);

pub struct WindowsUia {
    cache: Vec<AccessibilityNode>,
    elements: Vec<IUIAutomationElement>,
    automation: Option<IUIAutomation>,
}

unsafe impl Send for WindowsUia {}

impl WindowsUia {
    pub fn new() -> Self {
        let automation = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
        };
        Self {
            cache: Vec::new(),
            elements: Vec::new(),
            automation,
        }
    }

    fn cache_request(automation: &IUIAutomation) -> Result<IUIAutomationCacheRequest, CoreError> {
        unsafe {
            let req = automation
                .CreateCacheRequest()
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            let _ = req.AddProperty(UIA_NamePropertyId);
            let _ = req.AddProperty(UIA_ControlTypePropertyId);
            let _ = req.AddProperty(UIA_IsPasswordPropertyId);
            let _ = req.AddProperty(UIA_IsEnabledPropertyId);
            let _ = req.AddProperty(UIA_IsOffscreenPropertyId);
            let _ = req.AddProperty(UIA_BoundingRectanglePropertyId);
            let _ = req.AddPattern(UIA_InvokePatternId);
            let _ = req.AddPattern(UIA_TogglePatternId);
            let _ = req.AddPattern(UIA_SelectionItemPatternId);
            let _ = req.AddPattern(UIA_ExpandCollapsePatternId);
            let _ = req.AddPattern(UIA_ValuePatternId);
            let _ = req.SetTreeScope(TreeScope_Element);
            Ok(req)
        }
    }
}

impl AccessibilityTree for WindowsUia {
    fn refresh(&mut self) -> Result<Vec<AccessibilityNode>, CoreError> {
        crate::dpi::enable_thread_dpi();
        let Some(automation) = self.automation.clone() else {
            return Ok(self.cache.clone());
        };
        unsafe {
            let cache = Self::cache_request(&automation)?;
            let hwnd = GetForegroundWindow();
            let root = if !hwnd.0.is_null() {
                automation
                    .ElementFromHandleBuildCache(hwnd, &cache)
                    .or_else(|_| automation.GetRootElementBuildCache(&cache))
            } else {
                automation.GetRootElementBuildCache(&cache)
            }
            .map_err(|e| CoreError::Backend(e.to_string()))?;
            let walker = automation
                .ControlViewWalker()
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            let deadline = Instant::now() + UIA_BUDGET;
            let mut visited = 0usize;
            let mut aligned = Vec::new();
            let mut nodes = Vec::new();
            collect_non_password(
                &walker,
                &cache,
                &root,
                0,
                deadline,
                &mut visited,
                &mut nodes,
                &mut aligned,
            )?;
            let indexed = index_visible_nodes(nodes);
            self.cache = indexed;
            self.elements = aligned;
            Ok(self.cache.clone())
        }
    }

    fn node(&self, id: u32) -> Option<&AccessibilityNode> {
        self.cache.iter().find(|n| n.id == id)
    }

    fn cached_nodes(&self) -> &[AccessibilityNode] {
        &self.cache
    }

    fn press(&mut self, id: u32) -> Result<(), CoreError> {
        if self.cache.is_empty() {
            let _ = self.refresh()?;
        }
        require_actionable_node(&self.cache, id)?;
        let element = self
            .elements
            .get((id as usize).saturating_sub(1))
            .cloned()
            .ok_or(CoreError::MissingElement(id))?;
        unsafe { invoke_press(&element) }
    }

    fn set_value(&mut self, id: u32, text: &str) -> Result<(), CoreError> {
        if self.cache.is_empty() {
            let _ = self.refresh()?;
        }
        require_actionable_node(&self.cache, id)?;
        let element = self
            .elements
            .get((id as usize).saturating_sub(1))
            .cloned()
            .ok_or(CoreError::MissingElement(id))?;
        unsafe {
            let pattern: IUIAutomationValuePattern = element
                .GetCachedPatternAs(UIA_ValuePatternId)
                .or_else(|_| element.GetCurrentPatternAs(UIA_ValuePatternId))
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            pattern
                .SetValue(&BSTR::from(text))
                .map_err(|e| CoreError::Backend(e.to_string()))?;
        }
        Ok(())
    }

    fn focus(&mut self, id: u32) -> Result<(), CoreError> {
        if self.cache.is_empty() {
            let _ = self.refresh()?;
        }
        require_actionable_node(&self.cache, id)?;
        let element = self
            .elements
            .get((id as usize).saturating_sub(1))
            .cloned()
            .ok_or(CoreError::MissingElement(id))?;
        unsafe {
            element
                .SetFocus()
                .map_err(|e| CoreError::Backend(e.to_string()))?;
        }
        Ok(())
    }

    fn foreground_window(&mut self) -> (Option<String>, Option<String>) {
        query_foreground_window()
    }

    fn visible_windows(&mut self) -> Vec<String> {
        query_visible_windows()
    }
}

fn query_foreground_window() -> (Option<String>, Option<String>) {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return (None, None);
        }
        let mut title_buf = [0u16; 512];
        let title_len = GetWindowTextW(hwnd, &mut title_buf);
        let title = if title_len > 0 {
            let s = String::from_utf16_lossy(&title_buf[..title_len as usize]);
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        } else {
            None
        };

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let app = if pid != 0 {
            if let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let mut path_buf = [0u16; 512];
                let mut len = path_buf.len() as u32;
                let app_name = if QueryFullProcessImageNameW(
                    handle,
                    PROCESS_NAME_FORMAT(0),
                    PWSTR(path_buf.as_mut_ptr()),
                    &mut len,
                )
                .is_ok()
                    && len > 0
                {
                    let full = String::from_utf16_lossy(&path_buf[..len as usize]);
                    std::path::Path::new(&full)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_string)
                } else {
                    None
                };
                let _ = CloseHandle(handle);
                app_name
            } else {
                None
            }
        } else {
            None
        };

        (app, title)
    }
}


fn window_app_and_title(hwnd: HWND) -> (Option<String>, Option<String>) {
    unsafe {
        if hwnd.0.is_null() {
            return (None, None);
        }
        let mut title_buf = [0u16; 512];
        let title_len = GetWindowTextW(hwnd, &mut title_buf);
        let title = if title_len > 0 {
            let s = String::from_utf16_lossy(&title_buf[..title_len as usize]);
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        } else {
            None
        };

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let app = if pid != 0 {
            if let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let mut path_buf = [0u16; 512];
                let mut len = path_buf.len() as u32;
                let app_name = if QueryFullProcessImageNameW(
                    handle,
                    PROCESS_NAME_FORMAT(0),
                    PWSTR(path_buf.as_mut_ptr()),
                    &mut len,
                )
                .is_ok()
                    && len > 0
                {
                    let full = String::from_utf16_lossy(&path_buf[..len as usize]);
                    std::path::Path::new(&full)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_string)
                } else {
                    None
                };
                let _ = CloseHandle(handle);
                app_name
            } else {
                None
            }
        } else {
            None
        };

        (app, title)
    }
}

fn query_visible_windows() -> Vec<String> {
    crate::dpi::enable_thread_dpi();
    let mut out: Vec<String> = Vec::new();
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let list = unsafe { &mut *(lparam.0 as *mut Vec<String>) };
        if list.len() >= 12 {
            return BOOL(0);
        }
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return BOOL(1);
            }
            let w = rect.right - rect.left;
            let h = rect.bottom - rect.top;
            if w < 80 || h < 40 {
                return BOOL(1);
            }
            let (app, title) = window_app_and_title(hwnd);
            let Some(title) = title else {
                return BOOL(1);
            };
            let exe = app.unwrap_or_else(|| "unknown".into());
            // Skip desktop shell container noise
            if exe.eq_ignore_ascii_case("TextInputHost.exe")
                || title == "Program Manager"
                || title == "Windows Input Experience"
            {
                return BOOL(1);
            }
            let short_title: String = title.chars().take(60).collect();
            list.push(format!(
                "{exe} \"{short_title}\" @ ({},{})-({},{})",
                rect.left, rect.top, rect.right, rect.bottom
            ));
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut out as *mut Vec<String> as isize));
    }
    out
}

#[allow(non_upper_case_globals)]
fn control_type_name(ct: UIA_CONTROLTYPE_ID) -> &'static str {
    match ct {
        UIA_ButtonControlTypeId => "Button",
        UIA_CheckBoxControlTypeId => "CheckBox",
        UIA_ComboBoxControlTypeId => "ComboBox",
        UIA_EditControlTypeId => "Edit",
        UIA_HyperlinkControlTypeId => "Hyperlink",
        UIA_ImageControlTypeId => "Image",
        UIA_ListItemControlTypeId => "ListItem",
        UIA_ListControlTypeId => "List",
        UIA_MenuControlTypeId => "Menu",
        UIA_MenuBarControlTypeId => "MenuBar",
        UIA_MenuItemControlTypeId => "MenuItem",
        UIA_RadioButtonControlTypeId => "RadioButton",
        UIA_TabControlTypeId => "Tab",
        UIA_TabItemControlTypeId => "TabItem",
        UIA_TextControlTypeId => "Text",
        UIA_ToolBarControlTypeId => "ToolBar",
        UIA_TreeControlTypeId => "Tree",
        UIA_TreeItemControlTypeId => "TreeItem",
        UIA_CustomControlTypeId => "Custom",
        UIA_GroupControlTypeId => "Group",
        UIA_DocumentControlTypeId => "Document",
        UIA_SplitButtonControlTypeId => "SplitButton",
        UIA_WindowControlTypeId => "Window",
        UIA_PaneControlTypeId => "Pane",
        UIA_DataItemControlTypeId => "DataItem",
        _ => "element",
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn collect_non_password(
    walker: &IUIAutomationTreeWalker,
    cache: &IUIAutomationCacheRequest,
    element: &IUIAutomationElement,
    depth: usize,
    deadline: Instant,
    visited: &mut usize,
    nodes: &mut Vec<AccessibilityNode>,
    elements: &mut Vec<IUIAutomationElement>,
) -> Result<(), CoreError> {
    if *visited >= MAX_UIA_VISITED || nodes.len() >= MAX_UIA_NODES || Instant::now() >= deadline {
        return Ok(());
    }
    *visited += 1;

    let is_password = unsafe { element.CachedIsPassword() }
        .or_else(|_| unsafe { element.CurrentIsPassword() })
        .unwrap_or(windows::Win32::Foundation::FALSE)
        .as_bool();
    if is_password {
        return Ok(());
    }

    let is_offscreen = unsafe { element.CachedIsOffscreen() }
        .or_else(|_| unsafe { element.CurrentIsOffscreen() })
        .unwrap_or(windows::Win32::Foundation::FALSE)
        .as_bool();
    let role = unsafe { element.CachedControlType() }
        .or_else(|_| unsafe { element.CurrentControlType() })
        .map(control_type_name)
        .unwrap_or("element");
    let name = unsafe { element.CachedName() }
        .or_else(|_| unsafe { element.CurrentName() })
        .map(|s| s.to_string())
        .unwrap_or_default();
    let rect = unsafe { element.CachedBoundingRectangle() }
        .or_else(|_| unsafe { element.CurrentBoundingRectangle() })
        .unwrap_or_default();
    let bw = rect.right - rect.left;
    let bh = rect.bottom - rect.top;

    // Keep visible named elements (and visible input fields) without burning
    // MAX_UIA_NODES on unnamed WebView2/Electron layout wrappers.
    let keep = !is_offscreen
        && bw > 0
        && bh > 0
        && (!name.trim().is_empty() || matches!(role, "Edit" | "ComboBox" | "Document"));
    if keep {
        let enabled = unsafe { element.CachedIsEnabled() }
            .or_else(|_| unsafe { element.CurrentIsEnabled() })
            .unwrap_or(windows::Win32::Foundation::TRUE)
            .as_bool();
        nodes.push(AccessibilityNode {
            id: 0,
            name,
            role: role.into(),
            is_password: false,
            enabled,
            bounds: (rect.left, rect.top, bw, bh),
        });
        elements.push(element.clone());
    }

    if depth >= MAX_UIA_DEPTH
        || *visited >= MAX_UIA_VISITED
        || nodes.len() >= MAX_UIA_NODES
        || Instant::now() >= deadline
    {
        return Ok(());
    }
    if let Ok(child) = unsafe { walker.GetFirstChildElementBuildCache(element, cache) } {
        unsafe {
            collect_non_password(
                walker,
                cache,
                &child,
                depth + 1,
                deadline,
                visited,
                nodes,
                elements,
            )?
        };
        let mut sibling = child;
        while *visited < MAX_UIA_VISITED
            && nodes.len() < MAX_UIA_NODES
            && Instant::now() < deadline
        {
            let Ok(next) = (unsafe { walker.GetNextSiblingElementBuildCache(&sibling, cache) })
            else {
                break;
            };
            unsafe {
                collect_non_password(
                    walker,
                    cache,
                    &next,
                    depth + 1,
                    deadline,
                    visited,
                    nodes,
                    elements,
                )?
            };
            sibling = next;
        }
    }
    Ok(())
}

unsafe fn invoke_press(element: &IUIAutomationElement) -> Result<(), CoreError> {
    for pattern in saiva_core::press_pattern_order() {
        match pattern {
            UiaPattern::Invoke => {
                if let Ok(p) = unsafe {
                    element
                        .GetCachedPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                        .or_else(|_| element.GetCurrentPatternAs(UIA_InvokePatternId))
                } {
                    unsafe { p.Invoke() }.map_err(|e| CoreError::Backend(e.to_string()))?;
                    return Ok(());
                }
            }
            UiaPattern::Toggle => {
                if let Ok(p) = unsafe {
                    element
                        .GetCachedPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                        .or_else(|_| element.GetCurrentPatternAs(UIA_TogglePatternId))
                } {
                    unsafe { p.Toggle() }.map_err(|e| CoreError::Backend(e.to_string()))?;
                    return Ok(());
                }
            }
            UiaPattern::SelectionItem => {
                if let Ok(p) = unsafe {
                    element
                        .GetCachedPatternAs::<IUIAutomationSelectionItemPattern>(
                            UIA_SelectionItemPatternId,
                        )
                        .or_else(|_| element.GetCurrentPatternAs(UIA_SelectionItemPatternId))
                } {
                    unsafe { p.Select() }.map_err(|e| CoreError::Backend(e.to_string()))?;
                    return Ok(());
                }
            }
            UiaPattern::ExpandCollapse => {
                if let Ok(p) = unsafe {
                    element
                        .GetCachedPatternAs::<IUIAutomationExpandCollapsePattern>(
                            UIA_ExpandCollapsePatternId,
                        )
                        .or_else(|_| element.GetCurrentPatternAs(UIA_ExpandCollapsePatternId))
                } {
                    unsafe { p.Expand() }.map_err(|e| CoreError::Backend(e.to_string()))?;
                    return Ok(());
                }
            }
            _ => {}
        }
    }
    unsafe { element.SetFocus() }.map_err(|e| CoreError::Backend(e.to_string()))?;
    Ok(())
}

#[allow(dead_code)]
fn _hwnd(_: HWND) {}
