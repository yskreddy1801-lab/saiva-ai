#![cfg(windows)]

use saiva_core::{
    index_visible_nodes, require_actionable_node, AccessibilityNode, AccessibilityTree, CoreError,
    UiaPattern,
};
use windows::core::BSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern,
    TreeScope_Element, UIA_BoundingRectanglePropertyId, UIA_ExpandCollapsePatternId,
    UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsPasswordPropertyId, UIA_NamePropertyId,
    UIA_SelectionItemPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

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
            let _ = req.AddProperty(UIA_IsPasswordPropertyId);
            let _ = req.AddProperty(UIA_IsEnabledPropertyId);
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
            let mut aligned = Vec::new();
            let mut nodes = Vec::new();
            collect_non_password(&automation, &cache, &root, &mut nodes, &mut aligned)?;
            let indexed = index_visible_nodes(nodes);
            self.cache = indexed;
            self.elements = aligned;
            Ok(self.cache.clone())
        }
    }

    fn node(&self, id: u32) -> Option<&AccessibilityNode> {
        self.cache.iter().find(|n| n.id == id)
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
}

unsafe fn collect_non_password(
    automation: &IUIAutomation,
    cache: &IUIAutomationCacheRequest,
    element: &IUIAutomationElement,
    nodes: &mut Vec<AccessibilityNode>,
    elements: &mut Vec<IUIAutomationElement>,
) -> Result<(), CoreError> {
    let is_password = unsafe { element.CachedIsPassword() }
        .or_else(|_| unsafe { element.CurrentIsPassword() })
        .unwrap_or(windows::Win32::Foundation::FALSE)
        .as_bool();
    if is_password {
        return Ok(());
    }
    let name = unsafe { element.CachedName() }
        .or_else(|_| unsafe { element.CurrentName() })
        .map(|s| s.to_string())
        .unwrap_or_default();
    let rect = unsafe { element.CachedBoundingRectangle() }
        .or_else(|_| unsafe { element.CurrentBoundingRectangle() })
        .unwrap_or_default();
    nodes.push(AccessibilityNode {
        id: 0,
        name,
        role: "element".into(),
        is_password: false,
        enabled: unsafe { element.CachedIsEnabled() }
            .or_else(|_| unsafe { element.CurrentIsEnabled() })
            .unwrap_or(windows::Win32::Foundation::TRUE)
            .as_bool(),
        bounds: (
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        ),
    });
    elements.push(element.clone());
    if nodes.len() > 150 {
        return Ok(());
    }
    let walker =
        unsafe { automation.ControlViewWalker() }.map_err(|e| CoreError::Backend(e.to_string()))?;
    if let Ok(child) = unsafe { walker.GetFirstChildElementBuildCache(element, cache) } {
        unsafe { collect_non_password(automation, cache, &child, nodes, elements)? };
        let mut sibling = child;
        while let Ok(next) = unsafe { walker.GetNextSiblingElementBuildCache(&sibling, cache) } {
            unsafe { collect_non_password(automation, cache, &next, nodes, elements)? };
            sibling = next;
            if nodes.len() > 150 {
                break;
            }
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
