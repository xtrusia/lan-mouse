//! Win32 clipboard, images are converted with the Windows Imaging Component.

use std::{ffi::c_void, mem::size_of, ptr, slice, thread, time::Duration};

use windows::{
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
        Graphics::{
            Gdi::{BI_BITFIELDS, BITMAPV5HEADER, HBITMAP, HPALETTE, LCS_GM_IMAGES},
            Imaging::{
                CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
                IWICBitmap, IWICImagingFactory, WICBitmapEncoderNoCache, WICBitmapIgnoreAlpha,
                WICConvertBitmapSource, WICDecodeMetadataCacheOnDemand,
            },
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
                StructuredStorage::CreateStreamOnHGlobal,
            },
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
                IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
                SetClipboardData,
            },
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Ole::{CF_BITMAP, CF_DIBV5, CF_UNICODETEXT},
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        },
    },
    core::{PCWSTR, w},
};

use super::{
    Clipboard, ClipboardError, PNG_LIMIT, Payload, TEXT_LIMIT, check_dimensions, png_dimensions,
};

const OPEN_ATTEMPTS: u32 = 10;
const OPEN_RETRY_INTERVAL: Duration = Duration::from_millis(25);
/// "sRGB"
const LCS_SRGB: u32 = 0x7352_4742;

impl From<windows::core::Error> for ClipboardError {
    fn from(e: windows::core::Error) -> Self {
        ClipboardError::Backend(e.to_string())
    }
}

/// Message-only window that owns the clipboard while it is written. It is
/// destroyed right after, so other applications never wait for its messages.
struct Owner(HWND);

impl Owner {
    fn new() -> Result<Self, ClipboardError> {
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR::null(),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )?
        };
        Ok(Self(window))
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// The clipboard is open while this exists.
struct Open;

impl Open {
    fn new(owner: Option<&Owner>) -> Result<Self, ClipboardError> {
        for _ in 0..OPEN_ATTEMPTS {
            if unsafe { OpenClipboard(owner.map(|o| o.0)) }.is_ok() {
                return Ok(Self);
            }
            thread::sleep(OPEN_RETRY_INTERVAL);
        }
        Err(ClipboardError::Busy)
    }

    /// copy of the global memory block stored for `format`
    fn get(&self, format: u32, limit: usize) -> Result<Vec<u8>, ClipboardError> {
        unsafe {
            let memory = HGLOBAL(GetClipboardData(format)?.0);
            let size = GlobalSize(memory);
            if size > limit {
                return Err(ClipboardError::Invalid("content too large"));
            }
            let data = GlobalLock(memory);
            if data.is_null() {
                return Err(windows::core::Error::from_win32().into());
            }
            let copy = slice::from_raw_parts(data.cast::<u8>(), size).to_vec();
            let _ = GlobalUnlock(memory);
            Ok(copy)
        }
    }

    fn set(&self, format: u32, parts: &[&[u8]]) -> Result<(), ClipboardError> {
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, parts.iter().map(|p| p.len()).sum())?;
            let mut target = GlobalLock(memory).cast::<u8>();
            if target.is_null() {
                let e = windows::core::Error::from_win32();
                let _ = GlobalFree(Some(memory));
                return Err(e.into());
            }
            for part in parts {
                ptr::copy_nonoverlapping(part.as_ptr(), target, part.len());
                target = target.add(part.len());
            }
            let _ = GlobalUnlock(memory);
            // the system owns the memory afterwards
            if let Err(e) = SetClipboardData(format, Some(HANDLE(memory.0))) {
                let _ = GlobalFree(Some(memory));
                return Err(e.into());
            }
        }
        Ok(())
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

enum Raw {
    Png(Vec<u8>),
    Bitmap(IWICBitmap),
    Text(Vec<u8>),
}

pub(super) struct WindowsClipboard {
    imaging: IWICImagingFactory,
    png_format: u32,
}

impl WindowsClipboard {
    pub(super) fn new() -> Result<Self, ClipboardError> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let imaging = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let png_format = RegisterClipboardFormatW(w!("PNG"));
            if png_format == 0 {
                return Err(windows::core::Error::from_win32().into());
            }
            Ok(Self {
                imaging,
                png_format,
            })
        }
    }

    fn read_raw(&self) -> Result<Option<Raw>, ClipboardError> {
        let available = |format| unsafe { IsClipboardFormatAvailable(format) }.is_ok();
        let clipboard = Open::new(None)?;
        if available(self.png_format) {
            let png = clipboard.get(self.png_format, PNG_LIMIT)?;
            return Ok(Some(Raw::Png(png)));
        }
        if available(CF_BITMAP.0.into()) {
            let bitmap = unsafe {
                let bitmap = HBITMAP(GetClipboardData(CF_BITMAP.0.into())?.0);
                // the alpha channel of clipboard bitmaps is usually unset
                self.imaging.CreateBitmapFromHBITMAP(
                    bitmap,
                    HPALETTE::default(),
                    WICBitmapIgnoreAlpha,
                )?
            };
            return Ok(Some(Raw::Bitmap(bitmap)));
        }
        if available(CF_UNICODETEXT.0.into()) {
            // UTF-8 is at least half as long as UTF-16
            let text = clipboard.get(CF_UNICODETEXT.0.into(), 2 * TEXT_LIMIT + 2)?;
            return Ok(Some(Raw::Text(text)));
        }
        Ok(None)
    }

    fn encode(&self, bitmap: &IWICBitmap) -> Result<Vec<u8>, ClipboardError> {
        let (mut width, mut height) = (0, 0);
        unsafe {
            bitmap.GetSize(&mut width, &mut height)?;
            check_dimensions(width, height)?;
            let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
            let encoder = self
                .imaging
                .CreateEncoder(&GUID_ContainerFormatPng, ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            encoder.CreateNewFrame(&mut frame, ptr::null_mut())?;
            let frame = frame.ok_or(ClipboardError::Invalid("image conversion failed"))?;
            frame.Initialize(None)?;
            frame.SetSize(width, height)?;
            let mut format = bitmap.GetPixelFormat()?;
            frame.SetPixelFormat(&mut format)?;
            frame.WriteSource(bitmap, ptr::null())?;
            frame.Commit()?;
            encoder.Commit()?;

            let mut stat = STATSTG::default();
            stream.Stat(&mut stat, STATFLAG_NONAME)?;
            if stat.cbSize > PNG_LIMIT as u64 {
                return Err(ClipboardError::Invalid("image too large"));
            }
            let mut png = vec![0u8; stat.cbSize as usize];
            let mut read = 0;
            stream.Seek(0, STREAM_SEEK_SET, None)?;
            stream
                .Read(
                    png.as_mut_ptr().cast::<c_void>(),
                    png.len() as u32,
                    Some(&mut read),
                )
                .ok()?;
            if read as usize != png.len() {
                return Err(ClipboardError::Invalid("image conversion failed"));
            }
            Ok(png)
        }
    }

    /// bottom-up 32 bit pixels
    fn decode(&self, png: &[u8]) -> Result<(BITMAPV5HEADER, Vec<u8>), ClipboardError> {
        let (width, height) = png_dimensions(png)?;
        let pixels = (|| unsafe {
            let stream = self.imaging.CreateStream()?;
            stream.InitializeFromMemory(png)?;
            let decoder = self.imaging.CreateDecoderFromStream(
                &stream,
                ptr::null(),
                WICDecodeMetadataCacheOnDemand,
            )?;
            let frame = decoder.GetFrame(0)?;
            let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame)?;
            let mut size = (0, 0);
            source.GetSize(&mut size.0, &mut size.1)?;
            if size != (width, height) {
                return Ok(None);
            }
            let mut pixels = vec![0u8; (width * height * 4) as usize];
            source.CopyPixels(ptr::null(), width * 4, &mut pixels)?;
            Ok(Some(pixels))
        })()
        .map_err(|_: windows::core::Error| ClipboardError::Invalid("undecodable image"))?
        .ok_or(ClipboardError::Invalid("image dimensions"))?;

        let mut flipped = Vec::with_capacity(pixels.len());
        for row in pixels.chunks_exact(width as usize * 4).rev() {
            flipped.extend_from_slice(row);
        }
        let header = BITMAPV5HEADER {
            bV5Size: size_of::<BITMAPV5HEADER>() as u32,
            bV5Width: width as i32,
            bV5Height: height as i32,
            bV5Planes: 1,
            bV5BitCount: 32,
            bV5Compression: BI_BITFIELDS,
            bV5SizeImage: flipped.len() as u32,
            bV5RedMask: 0x00ff_0000,
            bV5GreenMask: 0x0000_ff00,
            bV5BlueMask: 0x0000_00ff,
            bV5AlphaMask: 0xff00_0000,
            bV5CSType: LCS_SRGB,
            bV5Intent: LCS_GM_IMAGES as u32,
            ..Default::default()
        };
        Ok((header, flipped))
    }
}

impl Clipboard for WindowsClipboard {
    fn sequence(&mut self) -> u64 {
        unsafe { GetClipboardSequenceNumber() }.into()
    }

    fn read(&mut self) -> Result<Option<Payload>, ClipboardError> {
        let payload = match self.read_raw()? {
            None => return Ok(None),
            Some(Raw::Png(png)) => Payload::Png(png),
            Some(Raw::Bitmap(bitmap)) => Payload::Png(self.encode(&bitmap)?),
            Some(Raw::Text(text)) => {
                let units = text
                    .chunks_exact(2)
                    .map(|unit| u16::from_ne_bytes([unit[0], unit[1]]))
                    .take_while(|&unit| unit != 0)
                    .collect::<Vec<_>>();
                Payload::Text(String::from_utf16_lossy(&units))
            }
        };
        payload.validate()?;
        Ok(Some(payload))
    }

    fn write(&mut self, payload: &Payload) -> Result<(), ClipboardError> {
        let open = |owner: &Owner| -> Result<Open, ClipboardError> {
            let clipboard = Open::new(Some(owner))?;
            unsafe { EmptyClipboard()? };
            Ok(clipboard)
        };
        match payload {
            Payload::Text(text) => {
                let units = text
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_ne_bytes)
                    .collect::<Vec<_>>();
                let owner = Owner::new()?;
                open(&owner)?.set(CF_UNICODETEXT.0.into(), &[&units])
            }
            Payload::Png(png) => {
                let (header, pixels) = self.decode(png)?;
                let header = unsafe {
                    slice::from_raw_parts(
                        ptr::from_ref(&header).cast::<u8>(),
                        size_of::<BITMAPV5HEADER>(),
                    )
                };
                let owner = Owner::new()?;
                let clipboard = open(&owner)?;
                clipboard.set(self.png_format, &[png])?;
                // for applications that do not read PNG
                clipboard.set(CF_DIBV5.0.into(), &[header, &pixels])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2x1 pixels, red and transparent
    const IMAGE: &[u8] = include_bytes!("test.png");

    /// One test, because all of it uses the clipboard of the window station.
    #[test]
    #[ignore = "replaces the content of the clipboard"]
    fn clipboard_round_trip() {
        let mut clipboard = WindowsClipboard::new().unwrap();

        let before = clipboard.sequence();
        for text in ["한글😀\n\r\t\"\\".repeat(100_000), String::new()] {
            let payload = Payload::Text(text);
            clipboard.write(&payload).unwrap();
            assert_eq!(clipboard.read().unwrap(), Some(payload));
        }
        assert_ne!(clipboard.sequence(), before);

        let image = Payload::Png(IMAGE.to_vec());
        clipboard.write(&image).unwrap();
        let Some(Payload::Png(png)) = clipboard.read().unwrap() else {
            panic!("no image");
        };
        // the size of global memory may be rounded up
        assert!(png.starts_with(IMAGE));

        // applications without PNG support only provide a bitmap
        let (header, pixels) = clipboard.decode(IMAGE).unwrap();
        assert_eq!(pixels, [0, 0, 255, 255, 0, 0, 0, 0]);
        {
            let owner = Owner::new().unwrap();
            let open = Open::new(Some(&owner)).unwrap();
            unsafe { EmptyClipboard().unwrap() };
            let header = unsafe {
                slice::from_raw_parts(
                    ptr::from_ref(&header).cast::<u8>(),
                    size_of::<BITMAPV5HEADER>(),
                )
            };
            open.set(CF_DIBV5.0.into(), &[header, &pixels]).unwrap();
        }
        let Some(Payload::Png(png)) = clipboard.read().unwrap() else {
            panic!("no image");
        };
        assert_eq!(png_dimensions(&png).unwrap(), (2, 1));
        let (_, pixels) = clipboard.decode(&png).unwrap();
        assert_eq!(pixels[..4], [0, 0, 255, 255]);

        // a damaged image does not replace the previous content
        let text = Payload::Text("previous".into());
        clipboard.write(&text).unwrap();
        assert!(matches!(
            clipboard.write(&Payload::Png(IMAGE[..24].to_vec())),
            Err(ClipboardError::Invalid(_))
        ));
        assert_eq!(clipboard.read().unwrap(), Some(text));
    }
}
