//! Puts images on the clipboard and into files.

use alloc::vec;
use core::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL, HWND};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Storage::FileSystem::CREATE_ALWAYS;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows_sys::Win32::System::Threading::Sleep;
use windows_sys::Win32::UI::Controls::Dialogs::*;

use windows_sys::w;

use crate::capture::Surface;
use crate::config::{self, Config};
use crate::png;
use crate::text::{Text, copy_to, from_ptr};
use crate::threads::parallel;

/// Global memory with a copy of some data at its end, the way the clipboard takes it.
struct Block(HGLOBAL);

unsafe impl Sync for Block {}

impl Block {
    unsafe fn new(size: usize, fill: &dyn Fn(*mut u8)) -> Block {
        let block = Block(GlobalAlloc(GMEM_MOVEABLE, size));
        let memory = GlobalLock(block.0);
        if !memory.is_null() {
            fill(memory.cast());
            GlobalUnlock(block.0);
        }
        block
    }

    unsafe fn copy_of(data: &[u8]) -> Block {
        Block::new(data.len(), &|to| {
            to.copy_from_nonoverlapping(data.as_ptr(), data.len())
        })
    }

    /// What every program understands: a header and the rows, the last one first, without a
    /// fourth channel. Windows makes `CF_DIBV5` and `CF_BITMAP` out of it for those who ask.
    unsafe fn bitmap(image: &Surface) -> Block {
        struct Target(*mut u8);
        unsafe impl Sync for Target {}

        const HEADER: usize = size_of::<BITMAPINFOHEADER>();
        let (width, height) = (image.width as usize, image.height as usize);
        let row = (width * 3).next_multiple_of(4);
        let header = BITMAPINFOHEADER {
            biSize: HEADER as u32,
            biWidth: image.width,
            biHeight: image.height,
            biPlanes: 1,
            biBitCount: 24,
            biCompression: BI_RGB,
            biSizeImage: (row * height) as u32,
            ..core::mem::zeroed()
        };
        Block::new(HEADER + row * height, &|to| {
            to.copy_from_nonoverlapping((&raw const header).cast(), HEADER);
            let to = Target(to.add(HEADER));
            let pixels = image.pixels();
            // Most of the time goes into getting the memory, which several threads do faster.
            let rows = (256 * 1024usize).div_ceil(row);
            parallel(height.div_ceil(rows), &|part| {
                let to = &to;
                for y in part * rows..((part + 1) * rows).min(height) {
                    let from = &pixels[(height - 1 - y) * width..][..width];
                    let to = core::slice::from_raw_parts_mut(to.0.add(y * row), row);
                    let (to, rest) = to.split_at_mut(width * 3);
                    for (to, from) in to.as_chunks_mut::<3>().0.iter_mut().zip(from) {
                        let [blue, green, red, _] = from.to_le_bytes();
                        *to = [blue, green, red];
                    }
                    rest.fill(0);
                }
            });
        })
    }

    /// Hands it over. The clipboard owns it from then on.
    unsafe fn offer(mut self, format: u32) -> bool {
        let taken = !self.0.is_null() && !SetClipboardData(format, self.0).is_null();
        if taken {
            self.0 = null_mut();
        }
        taken
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { GlobalFree(self.0) };
        }
    }
}

/// Another program may hold the clipboard for a moment.
unsafe fn open_clipboard(owner: HWND) -> bool {
    for _ in 0..12 {
        if OpenClipboard(owner) != 0 {
            EmptyClipboard();
            return true;
        }
        Sleep(15);
    }
    false
}

/// An image in the formats the clipboard gets: PNG and `CF_DIB`.
pub struct Copy([Block; 2]);

impl Copy {
    pub unsafe fn new(image: &Surface, png: &[u8]) -> Copy {
        Copy([Block::copy_of(png), Block::bitmap(image)])
    }

    pub unsafe fn put_on_clipboard(self, owner: HWND) -> bool {
        if !open_clipboard(owner) {
            return false;
        }
        let formats = [RegisterClipboardFormatW(w!("PNG")), CF_DIB as u32];
        let mut taken = false;
        for (block, format) in self.0.into_iter().zip(formats) {
            taken |= block.offer(format);
        }
        CloseClipboard();
        taken
    }
}

pub unsafe fn copy_text(owner: HWND, text: &Text) -> bool {
    let bytes = core::slice::from_raw_parts(text.z().cast(), (text.len() + 1) * 2);
    let block = Block::copy_of(bytes);
    let taken = open_clipboard(owner) && block.offer(CF_UNICODETEXT as u32);
    CloseClipboard();
    taken
}

pub fn encode(image: &Surface) -> alloc::vec::Vec<u8> {
    png::encode(image.pixels(), image.width as usize)
}

pub unsafe fn save(path: &Text, png: &[u8]) -> bool {
    config::write(path, CREATE_ALWAYS, png)
}

/// Asks where to save. The dialog is only loaded when it is needed.
pub unsafe fn ask_path(owner: HWND, config: &Config) -> Option<Text> {
    // The dialog is made of COM objects.
    CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
    let library = LoadLibraryExW(w!("comdlg32.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
    let show = GetProcAddress(library, c"GetSaveFileNameW".as_ptr().cast())?;
    let show: unsafe extern "system" fn(*mut OPENFILENAMEW) -> i32 = core::mem::transmute(show);

    let mut path = vec![0; 1024];
    copy_to(&text!("~.png", config::file_name()), &mut path);
    let folder = config.save_folder();
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: w!("PNG image\0*.png\0All files\0*.*\0"),
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        lpstrInitialDir: if folder.is_empty() {
            null()
        } else {
            folder.z()
        },
        lpstrDefExt: w!("png"),
        lpstrTitle: w!("Save screenshot"),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER,
        ..core::mem::zeroed()
    };
    (show(&mut dialog) != 0).then(|| text!("~", from_ptr(path.as_ptr())))
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn bytes(block: &Block) -> std::vec::Vec<u8> {
        let size = windows_sys::Win32::System::Memory::GlobalSize(block.0);
        let data = core::slice::from_raw_parts(GlobalLock(block.0).cast::<u8>(), size).to_vec();
        GlobalUnlock(block.0);
        data
    }

    #[test]
    fn the_clipboard_gets_the_same_pixels() {
        unsafe {
            let image = Surface::new(333, 77).unwrap();
            for index in 0..333 * 77 {
                *image.pixels.add(index) = (index as u32).wrapping_mul(0x9E37_79B1) | 0xFF << 24;
            }
            let png = encode(&image);
            let copy = Copy::new(&image, &png);
            assert_eq!(bytes(&copy.0[0])[..png.len()], png);
            let data = bytes(&copy.0[1]);
            let field = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
            assert_eq!([field(0), field(4), field(8)], [40, 333, 77]);
            assert_eq!([field(12), field(16)], [1 | 24 << 16, BI_RGB]);
            // 333 pixels are 999 bytes, and rows end at a multiple of four.
            let rows = data[40..][..1000 * 77].as_chunks::<1000>().0;
            for (row, pixels) in rows.iter().rev().zip(image.pixels().as_chunks::<333>().0) {
                let pixels = pixels
                    .iter()
                    .flat_map(|pixel| pixel.to_le_bytes()[..3].to_vec());
                assert!(row.iter().copied().eq(pixels.chain([0])));
            }
        }
    }
}
