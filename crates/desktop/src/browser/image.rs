//! Write a snapshot `CGImage` straight to PNG files with ImageIO, off the main thread.
//!
//! No intermediate TIFF, bitmap or byte buffer is made in our process: ImageIO streams the
//! encoded file to disk. The thumbnail is drawn into a small bitmap context, so the only
//! pixels we allocate are the thumbnail's.

use std::{ffi::c_void, path::Path};

type CFTypeRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: CFTypeRef,
        buffer: *const u8,
        length: isize,
        is_directory: bool,
    ) -> CFTypeRef;
    fn CFStringCreateWithBytes(
        allocator: CFTypeRef,
        bytes: *const u8,
        length: isize,
        encoding: u32,
        external: bool,
    ) -> CFTypeRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGImageGetWidth(image: CFTypeRef) -> usize;
    fn CGImageGetHeight(image: CFTypeRef) -> usize;
    fn CGColorSpaceCreateDeviceRGB() -> CFTypeRef;
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: CFTypeRef,
        bitmap_info: u32,
    ) -> CFTypeRef;
    fn CGContextSetInterpolationQuality(context: CFTypeRef, quality: i32);
    fn CGContextDrawImage(context: CFTypeRef, rect: CGRect, image: CFTypeRef);
    fn CGBitmapContextCreateImage(context: CFTypeRef) -> CFTypeRef;
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageDestinationCreateWithURL(
        url: CFTypeRef,
        kind: CFTypeRef,
        count: usize,
        options: CFTypeRef,
    ) -> CFTypeRef;
    fn CGImageDestinationAddImage(destination: CFTypeRef, image: CFTypeRef, properties: CFTypeRef);
    fn CGImageDestinationFinalize(destination: CFTypeRef) -> bool;
}

const UTF8: u32 = 0x0800_0100;
const PREMULTIPLIED_LAST: u32 = 1;
const INTERPOLATION_HIGH: i32 = 3;

/// Releases a Core Foundation object when dropped.
struct Owned(CFTypeRef);
impl Owned {
    fn new(object: CFTypeRef) -> Option<Self> {
        (!object.is_null()).then_some(Self(object))
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: `Owned` holds one +1 reference to a valid CF object.
        unsafe { CFRelease(self.0) };
    }
}

/// A retained, immutable `CGImage`. Core Graphics images are safe to use from any thread.
pub(crate) struct Snapshot(Owned);

// SAFETY: CGImage is immutable and documented as thread safe; we only read it.
unsafe impl Send for Snapshot {}

impl Snapshot {
    /// Retain `image`, a `CGImageRef`.
    ///
    /// # Safety
    /// `image` must be null or a valid `CGImageRef`.
    pub(crate) unsafe fn retain(image: *const c_void) -> Option<Self> {
        if image.is_null() {
            return None;
        }
        // SAFETY: the caller guarantees a valid CGImage.
        Owned::new(unsafe { CFRetain(image) }).map(Self)
    }

    pub(crate) fn size(&self) -> (usize, usize) {
        // SAFETY: the snapshot holds a valid CGImage.
        unsafe { (CGImageGetWidth(self.0.0), CGImageGetHeight(self.0.0)) }
    }

    /// Encode the image to `path` and a thumbnail no larger than `max` to `thumbnail`.
    /// Consumes the snapshot, so its pixels are released before this returns.
    pub(crate) fn write_png(
        self,
        path: &Path,
        thumbnail: &Path,
        max: (usize, usize),
    ) -> Result<(), String> {
        write(path, &self.0)?;
        let (width, height) = self.size();
        if width == 0 || height == 0 {
            return Err("The snapshot is empty".into());
        }
        let scale = (max.0 as f64 / width as f64)
            .min(max.1 as f64 / height as f64)
            .min(1.);
        let (w, h) = (
            ((width as f64 * scale).round() as usize).max(1),
            ((height as f64 * scale).round() as usize).max(1),
        );
        // SAFETY: plain Core Graphics calls on objects created here; each is released by
        // `Owned`. A null data pointer lets Core Graphics own the small bitmap.
        let small = unsafe {
            let space = Owned::new(CGColorSpaceCreateDeviceRGB()).ok_or("No color space")?;
            let context = Owned::new(CGBitmapContextCreate(
                std::ptr::null_mut(),
                w,
                h,
                8,
                0,
                space.0,
                PREMULTIPLIED_LAST,
            ))
            .ok_or("Could not create the thumbnail")?;
            CGContextSetInterpolationQuality(context.0, INTERPOLATION_HIGH);
            CGContextDrawImage(
                context.0,
                CGRect {
                    x: 0.,
                    y: 0.,
                    width: w as f64,
                    height: h as f64,
                },
                self.0.0,
            );
            Owned::new(CGBitmapContextCreateImage(context.0))
                .ok_or("Could not create the thumbnail")?
        };
        drop(self);
        write(thumbnail, &small)
    }
}

fn write(path: &Path, image: &Owned) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    let kind = b"public.png";
    // SAFETY: the buffers outlive the calls; every created object is released by `Owned`.
    unsafe {
        let url = Owned::new(CFURLCreateFromFileSystemRepresentation(
            std::ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
            false,
        ))
        .ok_or("Invalid image path")?;
        let kind = Owned::new(CFStringCreateWithBytes(
            std::ptr::null(),
            kind.as_ptr(),
            kind.len() as isize,
            UTF8,
            false,
        ))
        .ok_or("Invalid image type")?;
        let destination = Owned::new(CGImageDestinationCreateWithURL(
            url.0,
            kind.0,
            1,
            std::ptr::null(),
        ))
        .ok_or("Could not create the PNG file")?;
        CGImageDestinationAddImage(destination.0, image.0, std::ptr::null());
        if !CGImageDestinationFinalize(destination.0) {
            return Err("Could not write the PNG file".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_png_and_a_thumbnail_from_a_cgimage() {
        let dir = tempfile::tempdir().unwrap();
        // Make a 400x200 image the same way the thumbnail path does.
        let image = unsafe {
            let space = Owned::new(CGColorSpaceCreateDeviceRGB()).unwrap();
            let context = Owned::new(CGBitmapContextCreate(
                std::ptr::null_mut(),
                400,
                200,
                8,
                0,
                space.0,
                PREMULTIPLIED_LAST,
            ))
            .unwrap();
            let image = Owned::new(CGBitmapContextCreateImage(context.0)).unwrap();
            Snapshot::retain(image.0).unwrap()
        };
        assert_eq!(image.size(), (400, 200));
        let (full, small) = (dir.path().join("a.png"), dir.path().join("a.thumb.png"));
        image.write_png(&full, &small, (160, 120)).unwrap();
        // A PNG's IHDR chunk holds the big-endian width and height at bytes 16..24.
        let dimensions = |path: &Path| {
            let bytes = std::fs::read(path).unwrap();
            assert_eq!(&bytes[1..4], b"PNG");
            let word = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
            (word(16), word(20))
        };
        assert_eq!(dimensions(&full), (400, 200));
        assert_eq!(dimensions(&small), (160, 80));
    }
}
