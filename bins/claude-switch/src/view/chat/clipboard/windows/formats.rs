//! Owned Windows clipboard data. GDI handles are not global memory and must be freed by type.

use std::mem::size_of;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows_sys::Win32::Graphics::Gdi::{
    CopyEnhMetaFileW, CopyMetaFileW, CreatePalette, DeleteEnhMetaFile, DeleteMetaFile, DeleteObject,
    GetEnhMetaFileBits, GetMetaFileBitsEx, GetPaletteEntries, HMETAFILE, PALETTEENTRY,
};
use windows_sys::Win32::System::DataExchange::{METAFILEPICT, SetClipboardData};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalFlags, GlobalLock, GlobalSize, GlobalUnlock,
};

const METAFILE: u32 = 3;
const PALETTE: u32 = 9;
const ENHMETAFILE: u32 = 14;
// winbase.h: GlobalFlags returns this for a handle that is not global memory.
const GMEM_INVALID_HANDLE: u32 = 0x8000;

pub(super) struct Entry {
    pub id: u32,
    handle: HANDLE,
    kind: Kind,
}

enum Kind {
    Global,
    Classic(HMETAFILE),
    Enhanced,
    Palette,
}

/// A movable global block made by a worker, unlocked before transfer to the window thread.
/// The integer is just the global handle, not a borrowed pointer or a thread-affine GDI object.
pub(super) struct PreparedBlock(usize);

impl PreparedBlock {
    pub fn copy(id: u32, bytes: &[u8]) -> Option<Self> {
        Some(Self::take(Entry::bytes(id, bytes)?))
    }

    pub fn fill(id: u32, size: usize, fill: impl FnOnce(&mut [u8]) -> Option<()>) -> Option<Self> {
        // SAFETY: The whole slice is initialized before passing it to Rust code.
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size) };
        if handle.is_null() {
            return None;
        }
        let entry = Entry { id, handle, kind: Kind::Global };
        entry.with_block(|ptr| fill(unsafe { std::slice::from_raw_parts_mut(ptr.cast(), size) }))??;
        Some(Self::take(entry))
    }

    fn take(mut entry: Entry) -> Self {
        let handle = std::mem::replace(&mut entry.handle, null_mut());
        Self(handle as usize)
    }

    pub fn into_entry(mut self, id: u32) -> Entry {
        let handle = std::mem::take(&mut self.0) as HGLOBAL;
        Entry { id, handle, kind: Kind::Global }
    }
}

impl Drop for PreparedBlock {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: An unpublished block is still ours, on either thread.
            unsafe { GlobalFree(self.0 as HGLOBAL) };
        }
    }
}

/// The caller holds the clipboard open for handles read from it.
impl Entry {
    pub fn bytes(id: u32, bytes: &[u8]) -> Option<Self> {
        let block = Self::allocate(id, bytes.len())?;
        if bytes.is_empty() {
            return Some(block);
        }
        block.with_block(|p| {
            // SAFETY: The block was allocated for exactly `bytes.len()` bytes.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast(), bytes.len()) };
        })?;
        Some(block)
    }

    fn allocate(id: u32, size: usize) -> Option<Self> {
        // SAFETY: The clipboard takes movable global memory, not a pointer from Rust's allocator.
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, size) };
        (!handle.is_null()).then_some(Self { id, handle, kind: Kind::Global })
    }

    fn with_block<T>(&self, f: impl FnOnce(*mut core::ffi::c_void) -> T) -> Option<T> {
        // SAFETY: This is called only for blocks allocated by `allocate`.
        with_global(self.handle, f)
    }

    pub fn duplicate(id: u32, source: HANDLE, left: usize) -> Option<(Self, usize)> {
        if source.is_null() {
            return None;
        }
        match id {
            METAFILE => classic(source, left),
            PALETTE => palette(source, left),
            ENHMETAFILE => {
                // SAFETY: CF_ENHMETAFILE is an HENHMETAFILE. Nulls ask for the size and an in-memory copy.
                let size = bounded(unsafe { GetEnhMetaFileBits(source, 0, null_mut()) } as usize, left)?;
                let handle = unsafe { CopyEnhMetaFileW(source, null()) };
                (!handle.is_null()).then_some((Self { id, handle, kind: Kind::Enhanced }, size))
            }
            // Standard HGLOBAL data and registered formats backed by global memory.
            1 | 4..=8 | 10..=13 | 15..=17 | 0xc000..=0xffff => {
                let size = unsafe { GlobalSize(source) };
                if size == 0 {
                    // A movable zero-byte allocation is valid but not lockable. GlobalSize
                    // also returns zero on an opaque handle; verify the handle before copying.
                    return (unsafe { GlobalFlags(source) } != GMEM_INVALID_HANDLE)
                        .then(|| Self::bytes(id, &[]).map(|entry| (entry, 0)))?;
                }
                bounded(size, left)?;
                let entry = with_global(source, |p| {
                    // SAFETY: The original HGLOBAL is locked and its allocated size is known.
                    Self::bytes(id, unsafe { std::slice::from_raw_parts(p.cast::<u8>(), size) })
                })??;
                Some((entry, size))
            }
            _ => None,
        }
    }

    pub fn publish(&mut self) -> bool {
        // SAFETY: The clipboard is open for writing. The handle has the storage its format requires.
        if unsafe { SetClipboardData(self.id, self.handle) }.is_null() {
            return false;
        }
        self.handle = null_mut(); // The OS now owns the handle, including a classic metafile's hMF.
        true
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        if self.handle.is_null() {
            return;
        }
        // SAFETY: An untransferred handle still belongs to this entry and is freed by its type.
        unsafe {
            match self.kind {
                Kind::Global => {
                    GlobalFree(self.handle);
                }
                Kind::Classic(meta) => {
                    DeleteMetaFile(meta);
                    GlobalFree(self.handle);
                }
                Kind::Enhanced => {
                    DeleteEnhMetaFile(self.handle);
                }
                Kind::Palette => {
                    DeleteObject(self.handle);
                }
            }
        }
    }
}

fn bounded(size: usize, left: usize) -> Option<usize> {
    (size != 0 && size <= left).then_some(size)
}

pub(super) fn with_global<T>(handle: HGLOBAL, f: impl FnOnce(*mut core::ffi::c_void) -> T) -> Option<T> {
    // SAFETY: `handle` is a global block (or GlobalLock fails). It remains locked for `f`.
    let ptr = unsafe { GlobalLock(handle) };
    if ptr.is_null() {
        return None;
    }
    let result = f(ptr);
    unsafe { GlobalUnlock(handle) };
    Some(result)
}

fn classic(source: HGLOBAL, left: usize) -> Option<(Entry, usize)> {
    let header = size_of::<METAFILEPICT>();
    if unsafe { GlobalSize(source) } < header {
        return None;
    }
    let mut data = with_global(source, |p| {
        // SAFETY: The CF_METAFILEPICT block is locked and large enough for the struct.
        unsafe { p.cast::<METAFILEPICT>().read_unaligned() }
    })?;
    if data.hMF.is_null() {
        return None;
    }
    let bits = bounded(unsafe { GetMetaFileBitsEx(data.hMF, 0, null_mut()) } as usize, left.checked_sub(header)?)?;
    let mut block = Entry::allocate(METAFILE, header)?;
    // SAFETY: Copy the in-memory WMF; the clipboard block itself only holds its handle and mapping.
    data.hMF = unsafe { CopyMetaFileW(data.hMF, null()) };
    if data.hMF.is_null() {
        return None;
    }
    block.kind = Kind::Classic(data.hMF);
    block.with_block(|p| unsafe { p.cast::<METAFILEPICT>().write_unaligned(data) })?;
    Some((block, bits + header))
}

fn palette(source: HANDLE, left: usize) -> Option<(Entry, usize)> {
    // SAFETY: With a null output pointer GetPaletteEntries returns the palette's entry count.
    let count = u16::try_from(unsafe { GetPaletteEntries(source, 0, 0, null_mut()) }).ok()?;
    let size = 4 + usize::from(count) * size_of::<PALETTEENTRY>();
    if count == 0 || size > left {
        return None;
    }
    // LOGPALETTE has two WORDs followed by `count` PALETTEENTRYs, each four bytes.
    let mut log = vec![0u16; size / 2];
    log[..2].copy_from_slice(&[0x300, count]);
    let n = u32::from(count);
    // SAFETY: The tail of `log` has room for all `n` entries and is aligned for LOGPALETTE.
    if unsafe { GetPaletteEntries(source, 0, n, log.as_mut_ptr().add(2).cast()) } != n {
        return None;
    }
    let handle = unsafe { CreatePalette(log.as_ptr().cast()) };
    (!handle.is_null()).then_some((Entry { id: PALETTE, handle, kind: Kind::Palette }, size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi::{
        CloseEnhMetaFile, CloseMetaFile, CreateEnhMetaFileW, CreateMetaFileW, LOGPALETTE, Rectangle,
    };

    #[test]
    fn an_empty_global_format_is_copied_without_trying_to_lock_it() {
        let original = Entry::bytes(0xc001, &[]).unwrap();
        let (copy, charged) = Entry::duplicate(original.id, original.handle, 0).unwrap();
        assert_eq!(charged, 0);
        assert_ne!(copy.handle, original.handle);
        drop(original);
        assert_eq!(unsafe { GlobalSize(copy.handle) }, 0);
        assert_ne!(unsafe { GlobalFlags(copy.handle) }, GMEM_INVALID_HANDLE);
        assert!(Entry::duplicate(0xc001, null_mut(), 0).is_none());
    }

    #[test]
    fn gdi_formats_copy_real_in_memory_objects_without_a_clipboard() {
        // Only memory DCs and GDI handles; this test never opens any clipboard.
        unsafe {
            let dc = CreateEnhMetaFileW(null_mut(), null(), null(), null());
            assert!(!dc.is_null());
            Rectangle(dc, 1, 2, 3, 4);
            let original = CloseEnhMetaFile(dc);
            assert!(!original.is_null());
            let original = Entry { id: ENHMETAFILE, handle: original, kind: Kind::Enhanced };
            let (copy, bytes) = Entry::duplicate(original.id, original.handle, 4096).unwrap();
            assert!(Entry::duplicate(original.id, original.handle, bytes - 1).is_none());
            drop(original);
            assert_eq!(GetEnhMetaFileBits(copy.handle, 0, null_mut()) as usize, bytes);

            let dc = CreateMetaFileW(null());
            assert!(!dc.is_null());
            Rectangle(dc, 1, 2, 3, 4);
            let meta = CloseMetaFile(dc);
            assert!(!meta.is_null());
            let mut original = Entry::allocate(METAFILE, size_of::<METAFILEPICT>()).unwrap();
            original.kind = Kind::Classic(meta);
            let data = METAFILEPICT { mm: 8, xExt: 16, yExt: 32, hMF: meta };
            original.with_block(|p| p.cast::<METAFILEPICT>().write_unaligned(data)).unwrap();
            let (copy, bytes) = Entry::duplicate(original.id, original.handle, 4096).unwrap();
            drop(original);
            let got = copy.with_block(|p| p.cast::<METAFILEPICT>().read_unaligned()).unwrap();
            assert_eq!((got.mm, got.xExt, got.yExt), (8, 16, 32));
            assert_eq!(GetMetaFileBitsEx(got.hMF, 0, null_mut()) as usize + size_of::<METAFILEPICT>(), bytes);

            let entry = PALETTEENTRY { peRed: 5, peGreen: 12, peBlue: 28, peFlags: 0 };
            let log = LOGPALETTE { palVersion: 0x300, palNumEntries: 1, palPalEntry: [entry] };
            let handle = CreatePalette(&log);
            assert!(!handle.is_null());
            let original = Entry { id: PALETTE, handle, kind: Kind::Palette };
            let (copy, _) = Entry::duplicate(original.id, original.handle, 16).unwrap();
            drop(original);
            let mut got = PALETTEENTRY::default();
            assert_eq!(GetPaletteEntries(copy.handle, 0, 1, &mut got), 1);
            assert_eq!((got.peRed, got.peGreen, got.peBlue), (5, 12, 28));
        }
    }
}
