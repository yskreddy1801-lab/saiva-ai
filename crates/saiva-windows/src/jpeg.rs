#![cfg(windows)]

use saiva_core::CoreError;
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat32bppBGRA,
    IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

/// Encode BGRA pixels as a JPEG using Windows Imaging Component.
pub fn encode_jpeg_wic(bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>, CoreError> {
    if width == 0 || height == 0 || bgra.len() < (width * height * 4) as usize {
        return Err(CoreError::Backend(
            "JPEG encode received an empty frame".into(),
        ));
    }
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
        frame
            .Initialize(props.as_ref())
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        frame
            .SetSize(width, height)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let mut format = GUID_WICPixelFormat32bppBGRA;
        frame
            .SetPixelFormat(&mut format)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let stride = width * 4;
        frame
            .WritePixels(height, stride, bgra)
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
