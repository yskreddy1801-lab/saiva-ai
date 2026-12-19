#![cfg(windows)]

use saiva_core::{AccessibilityNode, AccessibilityTree, CoreError};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};

pub struct WindowsUia {
    cache: Vec<AccessibilityNode>,
    automation: Option<IUIAutomation>,
}

// COM interfaces are apartment-bound; the daemon owns this backend on one thread.
unsafe impl Send for WindowsUia {}

impl WindowsUia {
    pub fn new() -> Self {
        let automation = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
        };
        Self {
            cache: Vec::new(),
            automation,
        }
    }
}

impl AccessibilityTree for WindowsUia {
    fn refresh(&mut self) -> Result<Vec<AccessibilityNode>, CoreError> {
        let Some(automation) = &self.automation else {
            return Ok(self.cache.clone());
        };
        unsafe {
            let root = automation
                .GetRootElement()
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            let mut nodes = Vec::new();
            walk(automation, &root, &mut nodes, 1)?;
            self.cache = nodes.iter().filter(|n| !n.is_password).cloned().collect();
            Ok(self.cache.clone())
        }
    }

    fn node(&self, id: u32) -> Option<&AccessibilityNode> {
        self.cache.iter().find(|n| n.id == id)
    }

    fn press(&mut self, id: u32) -> Result<(), CoreError> {
        let node = self.node(id).ok_or(CoreError::MissingElement(id))?;
        if node.is_password {
            return Err(CoreError::PasswordExcluded);
        }
        Ok(())
    }

    fn set_value(&mut self, id: u32, _text: &str) -> Result<(), CoreError> {
        let node = self.node(id).ok_or(CoreError::MissingElement(id))?;
        if node.is_password {
            return Err(CoreError::PasswordExcluded);
        }
        Ok(())
    }

    fn focus(&mut self, id: u32) -> Result<(), CoreError> {
        if self.node(id).is_none() {
            return Err(CoreError::MissingElement(id));
        }
        Ok(())
    }
}

unsafe fn walk(
    automation: &IUIAutomation,
    element: &windows::Win32::UI::Accessibility::IUIAutomationElement,
    out: &mut Vec<AccessibilityNode>,
    next_id: u32,
) -> Result<u32, CoreError> {
    let is_password = unsafe { element.CurrentIsPassword() }
        .unwrap_or(windows::Win32::Foundation::FALSE)
        .as_bool();
    if is_password {
        return Ok(next_id);
    }
    let name = unsafe { element.CurrentName() }
        .map(|s| s.to_string())
        .unwrap_or_default();
    let rect = unsafe { element.CurrentBoundingRectangle() }.unwrap_or_default();
    out.push(AccessibilityNode {
        id: next_id,
        name,
        role: "element".into(),
        is_password: false,
        enabled: unsafe { element.CurrentIsEnabled() }
            .unwrap_or(windows::Win32::Foundation::TRUE)
            .as_bool(),
        bounds: (
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        ),
    });
    let mut id = next_id + 1;
    if out.len() > 150 {
        return Ok(id);
    }
    let walker =
        unsafe { automation.ControlViewWalker() }.map_err(|e| CoreError::Backend(e.to_string()))?;
    if let Ok(child) = unsafe { walker.GetFirstChildElement(element) } {
        id = unsafe { walk(automation, &child, out, id)? };
        let mut sibling = child;
        while let Ok(next) = unsafe { walker.GetNextSiblingElement(&sibling) } {
            id = unsafe { walk(automation, &next, out, id)? };
            sibling = next;
            if out.len() > 150 {
                break;
            }
        }
    }
    Ok(id)
}
