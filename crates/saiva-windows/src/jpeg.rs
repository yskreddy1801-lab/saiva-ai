#![cfg(windows)]

use saiva_core::CoreError;
use windows::core::PWSTR;
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
    IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, PROPBAG2};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;

/// Convert 32bpp BGRA pixels ([B, G, R, A]) into tightly packed 24bpp BGR
/// ([B, G, R], stride = width * 3) required by Windows WIC's JPEG encoder.
///
/// WIC JPEG does not support 32bppBGRA; requesting 32bppBGRA silently
/// negotiates 24bppBGR, and feeding 4-byte pixels into a 3-byte buffer
/// stretches the image horizontally by 4/3, crops the right 25% of the
/// screen, and interleaves alpha bytes into RGB channels.
pub fn bgra_to_bgr24(bgra: &[u8], width: u32, height: u32) -> Vec<u8> {
    let pixel_count = (width as usize).saturating_mul(height as usize);
    let mut bgr = Vec::with_capacity(pixel_count * 3);
    for px in bgra.as_chunks::<4>().0.iter().take(pixel_count) {
        bgr.push(px[0]);
        bgr.push(px[1]);
        bgr.push(px[2]);
    }
    bgr
}

/// Screenshot JPEG quality. The planner uploads every frame, so size is latency.
const JPEG_QUALITY: f32 = 0.8;

/// Encode BGRA pixels as a JPEG using Windows Imaging Component.
pub fn encode_jpeg_wic(bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>, CoreError> {
    let expected_bgra = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .unwrap_or(0);
    if width == 0 || height == 0 || bgra.len() < expected_bgra {
        return Err(CoreError::Backend(
            "JPEG encode received an empty frame".into(),
        ));
    }
    let bgr = bgra_to_bgr24(bgra, width, height);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| CoreError::Backend(e.to_string()))?;
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let mut frame = None;
        let mut props = None;
        encoder
            .CreateNewFrame(&mut frame, &mut props)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let frame = frame.ok_or_else(|| CoreError::Backend("WIC frame missing".into()))?;
        if let Some(bag) = props.as_ref() {
            let mut name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
            let option = PROPBAG2 {
                pstrName: PWSTR(name.as_mut_ptr()),
                ..Default::default()
            };
            // An encoder that refuses the option keeps its default quality.
            let _ = bag.Write(1, &option, &VARIANT::from(JPEG_QUALITY));
        }
        frame
            .Initialize(props.as_ref())
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        frame
            .SetSize(width, height)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame
            .SetPixelFormat(&mut format)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        if format != GUID_WICPixelFormat24bppBGR {
            return Err(CoreError::Backend(format!(
                "WIC JPEG negotiated unexpected pixel format: {format:?}"
            )));
        }
        let stride = width
            .checked_mul(3)
            .ok_or_else(|| CoreError::Backend("JPEG stride overflow".into()))?;
        frame
            .WritePixels(height, stride, &bgr)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        frame
            .Commit()
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        encoder
            .Commit()
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        read_stream(&stream)
    }
}

unsafe fn read_stream(stream: &windows::Win32::System::Com::IStream) -> Result<Vec<u8>, CoreError> {
    use windows::Win32::System::Com::{STREAM_SEEK_END, STREAM_SEEK_SET};
    let mut end = 0u64;
    unsafe {
        stream
            .Seek(0, STREAM_SEEK_END, Some(&mut end))
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        stream
            .Seek(0, STREAM_SEEK_SET, None)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
    }
    let mut buf = vec![0u8; end as usize];
    let mut read = 0u32;
    unsafe {
        stream
            .Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut read))
            .ok()
            .map_err(|e| CoreError::Backend(e.to_string()))?;
    }
    buf.truncate(read as usize);
    if buf.len() < 2 || buf[0] != 0xFF || buf[1] != 0xD8 {
        return Err(CoreError::Backend("WIC did not produce a JPEG".into()));
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Imaging::{
        WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
    };

    #[test]
    fn bgra_to_bgr24_strips_alpha_and_preserves_order() {
        let bgra = [10u8, 20, 30, 255, 40, 50, 60, 128];
        let bgr = bgra_to_bgr24(&bgra, 2, 1);
        assert_eq!(bgr, vec![10, 20, 30, 40, 50, 60]);
    }

    #[test]
    fn encode_jpeg_wic_preserves_full_width_without_horizontal_stretch() {
        let w = 1920u32;
        let h = 1080u32;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                if x < 320 {
                    bgra[i] = 240;
                    bgra[i + 1] = 20;
                    bgra[i + 2] = 20;
                    bgra[i + 3] = 255;
                } else if x >= 1600 {
                    bgra[i] = 20;
                    bgra[i + 1] = 20;
                    bgra[i + 2] = 240;
                    bgra[i + 3] = 255;
                } else {
                    bgra[i] = 128;
                    bgra[i + 1] = 128;
                    bgra[i + 2] = 128;
                    bgra[i + 3] = 255;
                }
            }
        }
        let jpeg = encode_jpeg_wic(&bgra, w, h).expect("JPEG encode succeeds");
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let stream = factory.CreateStream().unwrap();
            stream.InitializeFromMemory(&jpeg).unwrap();
            let decoder = factory
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .unwrap();
            let frame = decoder.GetFrame(0).unwrap();
            let mut dw = 0u32;
            let mut dh = 0u32;
            frame.GetSize(&mut dw, &mut dh).unwrap();
            assert_eq!((dw, dh), (w, h));
            let conv = factory.CreateFormatConverter().unwrap();
            conv.Initialize(
                &frame,
                &GUID_WICPixelFormat24bppBGR,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .unwrap();
            let mut decoded = vec![0u8; (w * h * 3) as usize];
            conv.CopyPixels(std::ptr::null(), w * 3, &mut decoded)
                .unwrap();
            let sample = |x: u32, y: u32| -> (u8, u8, u8) {
                let idx = ((y * w + x) * 3) as usize;
                (decoded[idx], decoded[idx + 1], decoded[idx + 2])
            };
            let (lb, lg, lr) = sample(100, 540);
            assert!(
                lb > 200 && lr < 60 && lg < 60,
                "left bar should be blue, got BGR=({lb},{lg},{lr})"
            );
            let (mb, mg, mr) = sample(960, 540);
            assert!(
                (mb as i32 - 128).abs() < 15
                    && (mg as i32 - 128).abs() < 15
                    && (mr as i32 - 128).abs() < 15,
                "center should be gray, got BGR=({mb},{mg},{mr})"
            );
            let (rb, rg, rr) = sample(1800, 540);
            assert!(
                rr > 200 && rb < 60 && rg < 60,
                "far-right bar at x=1800 should be red, got BGR=({rb},{rg},{rr})"
            );
        }
    }
}
