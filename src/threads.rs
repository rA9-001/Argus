//! Work that is spread over several cores.

use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{
    ALL_PROCESSOR_GROUPS, CreateThread, GetActiveProcessorCount, INFINITE, WaitForMultipleObjects,
};

/// Twice as many would encode an image hardly faster, for a quarter more work and 5 MB more memory.
const MOST: usize = 8;

struct Job<'a> {
    next: AtomicUsize,
    parts: usize,
    work: &'a (dyn Fn(usize) + Sync),
}

unsafe extern "system" fn run(job: *mut c_void) -> u32 {
    let job = unsafe { &*job.cast::<Job>() };
    loop {
        let part = job.next.fetch_add(1, Relaxed);
        if part >= job.parts {
            return 0;
        }
        (job.work)(part);
    }
}

/// Calls `work` once for every number below `parts`, and returns when all are done.
pub fn parallel(parts: usize, work: &(dyn Fn(usize) + Sync)) {
    let job = Job {
        next: AtomicUsize::new(0),
        parts,
        work,
    };
    let job = (&raw const job).cast_mut().cast();
    let cores = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) } as usize;
    let mut threads = [null_mut(); MOST];
    let mut count = 0;
    for _ in 1..parts.min(cores).min(MOST) {
        let thread = unsafe { CreateThread(null(), 0, Some(run), job, 0, null_mut()) };
        // Without it, the others do its part.
        if !thread.is_null() {
            threads[count] = thread;
            count += 1;
        }
    }
    unsafe {
        run(job);
        if count > 0 {
            WaitForMultipleObjects(count as u32, threads.as_ptr(), 1, INFINITE);
        }
        threads[..count]
            .iter()
            .for_each(|&thread| _ = CloseHandle(thread));
    }
}

/// One result for each part of a parallel job.
pub struct Slots<T>(Vec<UnsafeCell<Option<T>>>);

unsafe impl<T: Send> Sync for Slots<T> {}

impl<T> Slots<T> {
    pub fn new(count: usize) -> Self {
        Slots((0..count).map(|_| UnsafeCell::new(None)).collect())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Only for the thread that works on this part.
    pub fn set(&self, part: usize, value: T) {
        unsafe { *self.0[part].get() = Some(value) };
    }

    pub fn into_iter(self) -> impl Iterator<Item = T> {
        self.0.into_iter().filter_map(UnsafeCell::into_inner)
    }
}
