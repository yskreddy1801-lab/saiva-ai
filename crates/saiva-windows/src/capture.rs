#![cfg(windows)]

use std::thread;
use std::time::{Duration, Instant};

use saiva_core::{
    composite_private, draw_som_overlay, scale_to_max_edge, CaptureRect, CapturedFrame, CoreError,
    ScreenCapture, SomBox, WindowObservation, WindowProbe,
};
use windows::core::Interface;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ, HMONITOR, MONITORINFO, SRCCOPY,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, GetWindowRect, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};

use crate::dpi::enable_thread_dpi;
use crate::jpeg::encode_jpeg_wic;
use crate::private::{matching_hwnds, PrivateTarget};

/// Longest edge of the JPEG sent to the vision planner (downscaled for speed).
const MAX_EDGE: u32 = 1920;

pub struct WindowsCapture {
    private: Option<PrivateTarget>,
    prefer_wgc: bool,
}

impl WindowsCapture {
    pub fn new() -> Self {
        Self {
            private: None,
            prefer_wgc: true,
        }
    }
}

impl ScreenCapture for WindowsCapture {
    fn capture(&mut self) -> Result<CapturedFrame, CoreError> {
        self.capture_with_overlay(None)
    }

    fn capture_annotated(
        &mut self,
        boxes: &[SomBox],
        draw_ruler: bool,
    ) -> Result<CapturedFrame, CoreError> {
        self.capture_with_overlay(Some((boxes, draw_ruler)))
    }

    fn set_private_target(&mut self, app: Option<String>) -> Result<(), CoreError> {
        self.private = app.map(|exe| PrivateTarget {
            exe,
            pid: 0,
            start_time: 0,
        });
        Ok(())
    }

    fn window_observation(&mut self) -> Option<WindowObservation> {
        crate::observe::observe()
    }

    fn probe_window(&mut self, hwnd: u64, point: Option<(i32, i32)>) -> Option<WindowProbe> {
        Some(crate::observe::probe(hwnd, point))
    }
}

impl WindowsCapture {
    fn capture_with_overlay(
        &mut self,
        overlay: Option<(&[SomBox], bool)>,
    ) -> Result<CapturedFrame, CoreError> {
        enable_thread_dpi();
        crate::private::hold_mta();
        let effective_overlay = if self.private.is_some() {
            None
        } else {
            overlay
        };
        // Bind the frame to the window state just before the pixels are grabbed.
        let observation = crate::observe::observe();
        let bind = |mut frame: CapturedFrame| {
            frame.observation = observation.clone();
            frame
        };
        if self.prefer_wgc {
            match capture_wgc(self.private.as_ref(), effective_overlay) {
                Ok(frame) => return Ok(bind(frame)),
                Err(CoreError::PrivateFailedClosed(msg)) => {
                    return Err(CoreError::PrivateFailedClosed(msg));
                }
                Err(_) => {}
            }
        }
        capture_gdi(self.private.as_ref(), effective_overlay).map(bind)
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_frame(
    mut pixels: Vec<u8>,
    width: i32,
    height: i32,
    origin_x: i32,
    origin_y: i32,
    private: Option<&PrivateTarget>,
    overlay: Option<(&[SomBox], bool)>,
) -> Result<CapturedFrame, CoreError> {
    if let Some(target) = private {
        let windows = crate::private::matching_windows(target);
        if windows.is_empty() {
            return Err(CoreError::PrivateFailedClosed(
                "target app window missing".into(),
            ));
        }
        let rects: Vec<CaptureRect> = windows
            .iter()
            .map(|w| CaptureRect {
                left: w.left,
                top: w.top,
                right: w.right,
                bottom: w.bottom,
            })
            .collect();
        composite_private(&mut pixels, width, height, origin_x, origin_y, &rects);
    }
    crate::cursor::draw_cursor(&mut pixels, width, height, (origin_x, origin_y));
    let (nw, nh, mut scaled) = scale_to_max_edge(&pixels, width as u32, height as u32, MAX_EDGE);
    if private.is_none() {
        if let Some((boxes, draw_ruler)) = overlay {
            draw_som_overlay(
                &mut scaled,
                nw,
                nh,
                width.max(0) as u32,
                height.max(0) as u32,
                origin_x,
                origin_y,
                boxes,
                draw_ruler,
            );
        }
    }
    let jpeg = encode_jpeg_wic(&scaled, nw, nh)?;
    // Report the real desktop size (virtual-screen pixels), not the downscaled
    // JPEG size, so click/move/scroll coordinates stay in desktop pixels.
    Ok(CapturedFrame {
        width: width.max(0) as u32,
        height: height.max(0) as u32,
        jpeg,
        jpeg_width: nw,
        jpeg_height: nh,
        private_mode: private.is_some(),
        observation: None,
    })
}

fn capture_gdi(
    private: Option<&PrivateTarget>,
    overlay: Option<(&[SomBox], bool)>,
) -> Result<CapturedFrame, CoreError> {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if w <= 0 || h <= 0 {
            return Err(CoreError::Backend("virtual screen is empty".into()));
        }
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(CoreError::Backend("GetDC failed".into()));
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        let _ = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        let got = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if got == 0 {
            return Err(CoreError::Backend("GetDIBits failed".into()));
        }
        finish_frame(pixels, w, h, x, y, private, overlay)
    }
}

fn capture_wgc(
    private: Option<&PrivateTarget>,
    overlay: Option<(&[SomBox], bool)>,
) -> Result<CapturedFrame, CoreError> {
    crate::private::hold_mta();
    if let Some(target) = private {
        return capture_private_windows(target);
    }
    capture_all_monitors(overlay)
}

fn capture_private_windows(target: &PrivateTarget) -> Result<CapturedFrame, CoreError> {
    let hwnds = matching_hwnds(target);
    if hwnds.is_empty() {
        return Err(CoreError::PrivateFailedClosed(
            "target app window missing".into(),
        ));
    }
    unsafe {
        let origin_x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let origin_y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if width <= 0 || height <= 0 {
            return Err(CoreError::Backend("virtual screen is empty".into()));
        }
        let mut canvas = vec![0u8; (width * height * 4) as usize];
        let mut captured_any = false;
        for hwnd in hwnds {
            let Ok((pixels, ww, wh)) = capture_item_bgra(create_item_for_window(hwnd)?) else {
                continue;
            };
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                continue;
            }
            blit_bgra(
                &mut canvas,
                BlitDest {
                    width,
                    height,
                    origin_x,
                    origin_y,
                },
                rect.left,
                rect.top,
                &pixels,
                ww,
                wh,
            );
            captured_any = true;
        }
        if !captured_any {
            return Err(CoreError::PrivateFailedClosed(
                "Windows.Graphics.Capture could not capture the private target".into(),
            ));
        }
        finish_frame(canvas, width, height, origin_x, origin_y, None, None).map(|mut frame| {
            frame.private_mode = true;
            frame
        })
    }
}

fn capture_all_monitors(overlay: Option<(&[SomBox], bool)>) -> Result<CapturedFrame, CoreError> {
    unsafe {
        let origin_x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let origin_y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if width <= 0 || height <= 0 {
            return Err(CoreError::Backend("virtual screen is empty".into()));
        }
        let monitors = list_monitors();
        if monitors.is_empty() {
            return Err(CoreError::Backend(
                "no monitors available for capture".into(),
            ));
        }
        let mut canvas = vec![0u8; (width * height * 4) as usize];
        let mut captured_any = false;
        for (monitor, rect) in monitors {
            let Ok((pixels, ww, wh)) = capture_item_bgra(create_item_for_monitor(monitor)?) else {
                continue;
            };
            blit_bgra(
                &mut canvas,
                BlitDest {
                    width,
                    height,
                    origin_x,
                    origin_y,
                },
                rect.left,
                rect.top,
                &pixels,
                ww,
                wh,
            );
            captured_any = true;
        }
        if !captured_any {
            return Err(CoreError::Backend(
                "Windows.Graphics.Capture produced no monitor frame".into(),
            ));
        }
        finish_frame(canvas, width, height, origin_x, origin_y, None, overlay)
    }
}

fn list_monitors() -> Vec<(HMONITOR, RECT)> {
    unsafe extern "system" fn enum_proc(
        monitor: HMONITOR,
        _hdc: windows::Win32::Graphics::Gdi::HDC,
        _rect: *mut RECT,
        data: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::BOOL {
        let out = unsafe { &mut *(data.0 as *mut Vec<(HMONITOR, RECT)>) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            out.push((monitor, info.rcMonitor));
        }
        windows::core::BOOL(1)
    }

    let mut found = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            windows::Win32::Foundation::LPARAM(&mut found as *mut _ as isize),
        );
    }
    found
}

fn create_item_for_monitor(
    monitor: windows::Win32::Graphics::Gdi::HMONITOR,
) -> Result<GraphicsCaptureItem, CoreError> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|e| CoreError::Backend(e.to_string()))?;
    unsafe {
        interop
            .CreateForMonitor::<GraphicsCaptureItem>(monitor)
            .map_err(|e| CoreError::Backend(e.to_string()))
    }
}

fn create_item_for_window(hwnd: HWND) -> Result<GraphicsCaptureItem, CoreError> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|e| CoreError::Backend(e.to_string()))?;
    unsafe {
        interop
            .CreateForWindow::<GraphicsCaptureItem>(hwnd)
            .map_err(|e| CoreError::Backend(e.to_string()))
    }
}

fn d3d_device() -> Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice), CoreError> {
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .map_err(|e| CoreError::Backend(e.to_string()))?;
        let device = device.ok_or_else(|| CoreError::Backend("D3D11 device missing".into()))?;
        let context = context.ok_or_else(|| CoreError::Backend("D3D11 context missing".into()))?;
        let dxgi: IDXGIDevice = device
            .cast()
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let winrt: IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        Ok((device, context, winrt))
    }
}

fn capture_item_bgra(item: GraphicsCaptureItem) -> Result<(Vec<u8>, i32, i32), CoreError> {
    let (device, context, winrt) = d3d_device()?;
    let size = item.Size().map_err(|e| CoreError::Backend(e.to_string()))?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(CoreError::Backend("capture item has empty size".into()));
    }
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        size,
    )
    .map_err(|e| CoreError::Backend(e.to_string()))?;
    let session = pool
        .CreateCaptureSession(&item)
        .map_err(|e| CoreError::Backend(e.to_string()))?;
    // The cursor is composited in `finish_frame` for both capture paths.
    let _ = session.SetIsCursorCaptureEnabled(false);
    session
        .StartCapture()
        .map_err(|e| CoreError::Backend(e.to_string()))?;
    let deadline = Instant::now() + Duration::from_millis(800);
    let frame = loop {
        if let Ok(frame) = pool.TryGetNextFrame() {
            break frame;
        }
        if Instant::now() > deadline {
            let _ = session.Close();
            let _ = pool.Close();
            return Err(CoreError::Backend(
                "Windows.Graphics.Capture produced no frame".into(),
            ));
        }
        thread::sleep(Duration::from_millis(10));
    };
    let surface = frame
        .Surface()
        .map_err(|e| CoreError::Backend(e.to_string()))?;
    let access: IDirect3DDxgiInterfaceAccess = surface
        .cast()
        .map_err(|e| CoreError::Backend(e.to_string()))?;
    let texture: ID3D11Texture2D = unsafe {
        access
            .GetInterface()
            .map_err(|e| CoreError::Backend(e.to_string()))?
    };
    let pixels = unsafe { read_staging(&device, &context, &texture)? };
    let _ = session.Close();
    let _ = pool.Close();
    Ok((pixels, size.Width, size.Height))
}

unsafe fn read_staging(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
) -> Result<Vec<u8>, CoreError> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    desc.MiscFlags = 0;
    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut staging))
            .map_err(|e| CoreError::Backend(e.to_string()))?;
    }
    let staging = staging.ok_or_else(|| CoreError::Backend("staging texture missing".into()))?;
    unsafe { context.CopyResource(&staging, texture) };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| CoreError::Backend(e.to_string()))?;
    }
    let width = desc.Width as usize;
    let height = desc.Height as usize;
    let mut pixels = vec![0u8; width * height * 4];
    unsafe {
        let src = mapped.pData as *const u8;
        for y in 0..height {
            let src_row = src.add(y * mapped.RowPitch as usize);
            let dst_row = pixels.as_mut_ptr().add(y * width * 4);
            std::ptr::copy_nonoverlapping(src_row, dst_row, width * 4);
        }
        context.Unmap(&staging, 0);
    }
    Ok(pixels)
}

struct BlitDest {
    width: i32,
    height: i32,
    origin_x: i32,
    origin_y: i32,
}

fn blit_bgra(
    canvas: &mut [u8],
    dest: BlitDest,
    win_left: i32,
    win_top: i32,
    src: &[u8],
    src_w: i32,
    src_h: i32,
) {
    for y in 0..src_h {
        let dy = win_top - dest.origin_y + y;
        if dy < 0 || dy >= dest.height {
            continue;
        }
        for x in 0..src_w {
            let dx = win_left - dest.origin_x + x;
            if dx < 0 || dx >= dest.width {
                continue;
            }
            let si = ((y * src_w + x) * 4) as usize;
            let di = ((dy * dest.width + dx) * 4) as usize;
            if si + 4 <= src.len() && di + 4 <= canvas.len() {
                canvas[di..di + 4].copy_from_slice(&src[si..si + 4]);
            }
        }
    }
}
