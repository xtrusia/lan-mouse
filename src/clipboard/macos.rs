//! `NSPasteboard` through the Objective-C runtime.

use std::{
    ffi::{CStr, c_char, c_void},
    mem::transmute,
    ptr,
};

use core_foundation::{
    array::CFArray,
    base::TCFType,
    data::CFData,
    string::{CFString, CFStringRef},
};

use super::{Clipboard, ClipboardError, Payload, check_dimensions, png_dimensions};

type Id = *mut c_void;

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_msgSend();
    fn objc_retain(object: Id) -> Id;
    fn objc_release(object: Id);
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

/// `msg!(receiver, c"selector:", argument => Type, ...; ReturnType)`
macro_rules! msg {
    ($receiver:expr, $selector:literal $(, $arg:expr => $ty:ty)*; $ret:ty) => {{
        let send: unsafe extern "C" fn(Id, Id $(, $ty)*) -> $ret =
            transmute(objc_msgSend as unsafe extern "C" fn());
        send($receiver, sel_registerName($selector.as_ptr()) $(, $arg)*)
    }};
}

const TEXT: &str = "public.utf8-plain-text";
const PNG: &str = "public.png";
const TIFF: &str = "public.tiff";
/// set by password managers, see <https://nspasteboard.org>
const CONCEALED: &str = "org.nspasteboard.ConcealedType";

/// `NSBitmapImageFileTypePNG`
const FILE_TYPE_PNG: usize = 4;
const TIFF_LIMIT: usize = 128 * 1024 * 1024;

struct AutoreleasePool(*mut c_void);

impl AutoreleasePool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

fn class(name: &CStr) -> Id {
    let class = unsafe { objc_getClass(name.as_ptr()) };
    assert!(!class.is_null(), "AppKit class {name:?}");
    class
}

/// The returned bitmap lives as long as the current autorelease pool.
fn decode(image: &[u8]) -> Result<Id, ClipboardError> {
    let data = CFData::from_buffer(image);
    let bitmap = unsafe {
        msg!(class(c"NSBitmapImageRep"), c"imageRepWithData:", data.as_concrete_TypeRef() as Id => Id; Id)
    };
    if bitmap.is_null() {
        return Err(ClipboardError::Invalid("undecodable image"));
    }
    Ok(bitmap)
}

fn dimensions(bitmap: Id) -> Result<(u32, u32), ClipboardError> {
    let (width, height) = unsafe {
        (
            msg!(bitmap, c"pixelsWide"; isize),
            msg!(bitmap, c"pixelsHigh"; isize),
        )
    };
    let dimension =
        |d: isize| u32::try_from(d).map_err(|_| ClipboardError::Invalid("image dimensions"));
    Ok((dimension(width)?, dimension(height)?))
}

unsafe fn bytes(data: Id) -> Option<Vec<u8>> {
    (!data.is_null()).then(|| {
        unsafe { CFData::wrap_under_get_rule(data as _) }
            .bytes()
            .to_vec()
    })
}

fn tiff_to_png(tiff: &[u8]) -> Result<Vec<u8>, ClipboardError> {
    if tiff.len() > TIFF_LIMIT {
        return Err(ClipboardError::Invalid("image too large"));
    }
    let bitmap = decode(tiff)?;
    let (width, height) = dimensions(bitmap)?;
    check_dimensions(width, height)?;
    let png = unsafe {
        let properties = msg!(class(c"NSDictionary"), c"dictionary"; Id);
        bytes(msg!(
            bitmap, c"representationUsingType:properties:",
            FILE_TYPE_PNG => usize, properties => Id; Id
        ))
    };
    png.ok_or(ClipboardError::Invalid("image conversion failed"))
}

pub(super) struct MacClipboard {
    pasteboard: Id,
}

impl MacClipboard {
    pub(super) fn general() -> Self {
        let _pool = AutoreleasePool::new();
        let pasteboard = unsafe { msg!(class(c"NSPasteboard"), c"generalPasteboard"; Id) };
        Self::retain(pasteboard)
    }

    fn retain(pasteboard: Id) -> Self {
        assert!(!pasteboard.is_null(), "no pasteboard");
        Self {
            pasteboard: unsafe { objc_retain(pasteboard) },
        }
    }

    fn has_type(&self, wanted: &str) -> bool {
        let types = unsafe { msg!(self.pasteboard, c"types"; Id) };
        if types.is_null() {
            return false;
        }
        let types = unsafe { CFArray::<*const c_void>::wrap_under_get_rule(types as _) };
        types.iter().any(|t| {
            let t = unsafe { CFString::wrap_under_get_rule(*t as CFStringRef) };
            t == wanted
        })
    }

    fn data(&self, kind: &str) -> Option<Vec<u8>> {
        let kind = CFString::new(kind);
        unsafe {
            bytes(msg!(
                self.pasteboard, c"dataForType:",
                kind.as_concrete_TypeRef() as Id => Id; Id
            ))
        }
    }

    fn text(&self) -> Option<String> {
        let kind = CFString::new(TEXT);
        let text = unsafe {
            msg!(
                self.pasteboard, c"stringForType:",
                kind.as_concrete_TypeRef() as Id => Id; Id
            )
        };
        (!text.is_null())
            .then(|| unsafe { CFString::wrap_under_get_rule(text as CFStringRef) }.to_string())
    }

    fn set_data(&self, data: Id, kind: &str) -> Result<(), ClipboardError> {
        let kind = CFString::new(kind);
        let stored = unsafe {
            msg!(
                self.pasteboard, c"setData:forType:",
                data => Id, kind.as_concrete_TypeRef() as Id => Id; bool
            )
        };
        stored.then_some(()).ok_or(ClipboardError::Busy)
    }

    fn clear(&self) {
        unsafe { msg!(self.pasteboard, c"clearContents"; isize) };
    }
}

impl Drop for MacClipboard {
    fn drop(&mut self) {
        unsafe { objc_release(self.pasteboard) };
        self.pasteboard = ptr::null_mut();
    }
}

impl Clipboard for MacClipboard {
    fn sequence(&mut self) -> u64 {
        let _pool = AutoreleasePool::new();
        unsafe { msg!(self.pasteboard, c"changeCount"; isize) as u64 }
    }

    fn read(&mut self) -> Result<Option<Payload>, ClipboardError> {
        let _pool = AutoreleasePool::new();
        if self.has_type(CONCEALED) {
            return Ok(None);
        }
        let payload = if let Some(png) = self.data(PNG) {
            Payload::Png(png)
        } else if let Some(tiff) = self.data(TIFF) {
            Payload::Png(tiff_to_png(&tiff)?)
        } else if let Some(text) = self.text() {
            Payload::Text(text)
        } else {
            return Ok(None);
        };
        payload.validate()?;
        Ok(Some(payload))
    }

    fn write(&mut self, payload: &Payload) -> Result<(), ClipboardError> {
        let _pool = AutoreleasePool::new();
        match payload {
            Payload::Text(text) => {
                self.clear();
                let data = CFData::from_buffer(text.as_bytes());
                self.set_data(data.as_concrete_TypeRef() as Id, TEXT)
            }
            Payload::Png(png) => {
                let bitmap = decode(png)?;
                if dimensions(bitmap)? != png_dimensions(png)? {
                    return Err(ClipboardError::Invalid("image dimensions"));
                }
                let tiff = unsafe { msg!(bitmap, c"TIFFRepresentation"; Id) };
                let data = CFData::from_buffer(png);
                self.clear();
                self.set_data(data.as_concrete_TypeRef() as Id, PNG)?;
                // for applications that do not read PNG
                if !tiff.is_null() {
                    self.set_data(tiff, TIFF)?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a pasteboard other applications do not see
    struct Private(MacClipboard);

    impl Private {
        fn new() -> Self {
            let _pool = AutoreleasePool::new();
            let pasteboard =
                unsafe { msg!(class(c"NSPasteboard"), c"pasteboardWithUniqueName"; Id) };
            Self(MacClipboard::retain(pasteboard))
        }

        fn set(&self, data: &[u8], kind: &str) {
            let data = CFData::from_buffer(data);
            self.0
                .set_data(data.as_concrete_TypeRef() as Id, kind)
                .unwrap();
        }
    }

    impl Drop for Private {
        fn drop(&mut self) {
            unsafe { msg!(self.0.pasteboard, c"releaseGlobally"; ()) };
        }
    }

    /// 2x1 pixels, red and transparent
    const IMAGE: &[u8] = include_bytes!("test.png");

    #[test]
    fn text_round_trip() {
        let mut private = Private::new();
        let before = private.0.sequence();
        for text in ["한글😀\n\r\t\"\\".repeat(100_000), String::new()] {
            let payload = Payload::Text(text);
            private.0.write(&payload).unwrap();
            assert_eq!(private.0.read().unwrap(), Some(payload));
        }
        assert_ne!(private.0.sequence(), before);
    }

    #[test]
    fn image_round_trip_with_tiff_fallback() {
        let mut private = Private::new();
        let payload = Payload::Png(IMAGE.to_vec());
        private.0.write(&payload).unwrap();
        assert_eq!(private.0.read().unwrap(), Some(payload));

        let _pool = AutoreleasePool::new();
        let tiff = private.0.data(TIFF).expect("tiff representation");
        private.0.clear();
        private.set(&tiff, TIFF);
        let Some(Payload::Png(png)) = private.0.read().unwrap() else {
            panic!("no image");
        };
        assert_eq!(png_dimensions(&png).unwrap(), (2, 1));
    }

    #[test]
    fn damaged_image_keeps_previous_content() {
        let mut private = Private::new();
        let text = Payload::Text("previous".into());
        private.0.write(&text).unwrap();
        let damaged = Payload::Png(IMAGE[..24].to_vec());
        assert!(damaged.validate().is_ok());
        assert!(matches!(
            private.0.write(&damaged),
            Err(ClipboardError::Invalid(_))
        ));
        assert_eq!(private.0.read().unwrap(), Some(text));
    }

    #[test]
    fn concealed_content_is_skipped() {
        let mut private = Private::new();
        private.0.write(&Payload::Text("secret".into())).unwrap();
        private.set(b"", CONCEALED);
        assert_eq!(private.0.read().unwrap(), None);
    }
}
