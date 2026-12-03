//! Debug-only host sampling profiler (FSA_HPROF=1): another thread periodically suspends the
//! emulation thread, records its instruction pointer, and the hottest functions are printed
//! at exit using the PDB symbols next to the executable.

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        GetThreadContext, SymFromAddr, SymInitialize, SymSetOptions, CONTEXT, CONTEXT_CONTROL_AMD64, SYMBOL_INFO,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
    };

    pub struct Profiler {
        stop: Arc<AtomicBool>,
        t: Option<std::thread::JoinHandle<HashMap<(u64, u64), u64>>>,
    }

    struct SendHandle(HANDLE);
    unsafe impl Send for SendHandle {}

    impl Profiler {
        pub fn start() -> Profiler {
            let stop = Arc::new(AtomicBool::new(false));
            let h = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, GetCurrentThreadId()) };
            let h = SendHandle(h);
            let s = stop.clone();
            let t = std::thread::spawn(move || {
                let h = h;
                let mut hist: HashMap<(u64, u64), u64> = HashMap::new();
                while !s.load(Ordering::Relaxed) {
                    unsafe {
                        if SuspendThread(h.0) != u32::MAX {
                            #[repr(C, align(16))]
                            struct Aligned(CONTEXT);
                            let mut a: Aligned = std::mem::zeroed();
                            let ctx = &mut a.0;
                            ctx.ContextFlags = CONTEXT_CONTROL_AMD64;
                            let ok = GetThreadContext(h.0, ctx) != 0;
                            // Return address at the stack top: exact for leaf routines (memcpy & co).
                            let ret = if ok { std::ptr::read_volatile(ctx.Rsp as *const u64) } else { 0 };
                            ResumeThread(h.0);
                            if ok {
                                *hist.entry((ctx.Rip, ret)).or_insert(0) += 1;
                            } else {
                                *hist.entry((0, 0)).or_insert(0) += 1;
                            }
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
                unsafe { CloseHandle(h.0) };
                hist
            });
            Profiler { stop, t: Some(t) }
        }

        pub fn report(mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let hist = self.t.take().unwrap().join().unwrap();
            let total: u64 = hist.values().sum();
            let proc = unsafe { GetCurrentProcess() };
            let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_string_lossy().into_owned())).unwrap_or_default();
            let path = std::ffi::CString::new(dir).unwrap();
            unsafe {
                SymSetOptions(0x2 | 0x4 | 0x10); // UNDNAME | DEFERRED_LOADS | LOAD_LINES off
                if SymInitialize(proc, path.as_ptr() as *const u8, 1) == 0 {
                    eprintln!("SymInitialize failed");
                }
            }
            let sym = |addr: u64| -> String {
                #[repr(C)]
                struct Buf {
                    info: SYMBOL_INFO,
                    name: [u8; 512],
                }
                let mut b: Buf = unsafe { std::mem::zeroed() };
                b.info.SizeOfStruct = std::mem::size_of::<SYMBOL_INFO>() as u32;
                b.info.MaxNameLen = 512;
                let mut disp = 0u64;
                if unsafe { SymFromAddr(proc, addr, &mut disp, &mut b.info) } != 0 {
                    let p = b.info.Name.as_ptr() as *const u8;
                    let len = b.info.NameLen as usize;
                    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p, len) }).into_owned()
                } else {
                    format!("?{addr:X}")
                }
            };
            let mut by_fn: HashMap<String, u64> = HashMap::new();
            let mut callers: HashMap<String, HashMap<String, u64>> = HashMap::new();
            for ((rip, ret), n) in hist {
                let f = sym(rip);
                *callers.entry(f.clone()).or_default().entry(sym(ret)).or_insert(0) += n;
                *by_fn.entry(f).or_insert(0) += n;
            }
            let mut v: Vec<_> = by_fn.into_iter().collect();
            v.sort_by(|a, b| b.1.cmp(&a.1));
            eprintln!("host samples: {total}");
            for (k, (name, n)) in v.iter().take(std::env::var("FSA_HPROF_N").ok().and_then(|x| x.parse().ok()).unwrap_or(45)).enumerate() {
                eprintln!("  {:5.1}%  {}", *n as f64 * 100.0 / total as f64, name);
                if k < 3 {
                    let mut c: Vec<_> = callers[name].iter().collect();
                    c.sort_by(|a, b| b.1.cmp(a.1));
                    for (cn, cnt) in c.iter().take(5) {
                        eprintln!("          <- {:5.1}%  {}", **cnt as f64 * 100.0 / total as f64, cn);
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
pub use imp::Profiler;

#[cfg(not(windows))]
pub struct Profiler;
#[cfg(not(windows))]
impl Profiler {
    pub fn start() -> Profiler {
        Profiler
    }
    pub fn report(self) {}
}
