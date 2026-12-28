//! The few things the C runtime and the standard library would otherwise bring.

use core::alloc::{GlobalAlloc, Layout};
use core::ffi::c_void;
use core::panic::PanicInfo;

use windows_sys::Win32::System::Memory::{
    GetProcessHeap, HEAP_ZERO_MEMORY, HeapAlloc, HeapFree, HeapReAlloc,
};
use windows_sys::Win32::System::Threading::ExitProcess;

// The compiler emits calls to these on its own; ntdll has them on every system.
#[allow(dead_code)]
#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "C" {
    fn memcpy(to: *mut c_void, from: *const c_void, count: usize) -> *mut c_void;
    fn memmove(to: *mut c_void, from: *const c_void, count: usize) -> *mut c_void;
    fn memset(to: *mut c_void, value: i32, count: usize) -> *mut c_void;
    fn memcmp(a: *const c_void, b: *const c_void, count: usize) -> i32;
    fn strlen(text: *const i8) -> usize;
    fn wcslen(text: *const u16) -> usize;
    fn __chkstk();
}

/// The linker wants this from every program that calculates with fractions.
#[unsafe(no_mangle)]
static _fltused: i32 = 0;

/// The process heap. It aligns to 16 bytes, which is more than anything here asks for.
struct Heap;

#[global_allocator]
static HEAP: Heap = Heap;

unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        HeapAlloc(GetProcessHeap(), 0, layout.size()).cast()
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, layout.size()).cast()
    }
    unsafe fn dealloc(&self, memory: *mut u8, _: Layout) {
        /// Kept out of line, because the compiler puts a call to it everywhere.
        #[inline(never)]
        unsafe fn free(memory: *mut u8) {
            HeapFree(GetProcessHeap(), 0, memory.cast());
        }
        free(memory)
    }
    unsafe fn realloc(&self, memory: *mut u8, _: Layout, size: usize) -> *mut u8 {
        HeapReAlloc(GetProcessHeap(), 0, memory.cast(), size).cast()
    }
}

/// The name the linker looks for as the entry point.
#[unsafe(no_mangle)]
extern "system" fn mainCRTStartup() -> ! {
    unsafe { ExitProcess(crate::run()) }
}

/// Only a debug build still has code that mentions this. Nothing here is ever unwound.
#[cfg(debug_assertions)]
#[unsafe(no_mangle)]
extern "C" fn __CxxFrameHandler3() -> ! {
    unsafe { ExitProcess(102) }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    #[cfg(debug_assertions)]
    if let Some(place) = _info.location() {
        let line = crate::text::number(place.line() as i32);
        unsafe {
            crate::diagnose::complain(&text!("panicked at ~:~\r\n", text!(place.file()), line))
        };
    }
    unsafe { ExitProcess(101) }
}
